/**
 * The one line of the sessions place for a failure that a difference of versions explains, and for a
 * computer whose answer could not be read.
 *
 * Native code attaches the fit (the computer's KalaReach is older or newer than this application's)
 * only to a failure that the difference explains. The place says it for the computer in use, in one
 * line that names the computer and the one act, and says nothing where the failure carries no fit,
 * where the fit is another computer's, or where it belongs to an earlier attempt or connection. Where
 * the line shows, nothing else of the computer in use says why the list is not there.
 *
 * The scripted host stands in for native code and answers what the page asks of it. A case for an
 * open that could not be read gives it whole with one control, and the place follows the port's own
 * feed for whether a host is reached, as the shell hands it.
 */

import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostError, HostPort, HostRow, OtherHost, VersionFit } from '../../src/host/port'
import { failureMessage, failureVersionFit } from '../../src/host/port'
import { receivedFailure } from '../../src/host/tauri'
import { MobileSessionsOnPort } from './with-reader'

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

const LAPTOP: HostRow = {
  ...STUDIO,
  reference: 'laptop-reference',
  in_use: false,
  name: 'laptop',
  mark: '41b2-9c0d-77e1-02aa',
  in_contact: null
}

/** Native code's words for an answer of a shape this build cannot read: they are not for a person. */
const DECODE_WORDS = "the host's answer holds something that this application does not know"

/** A failure to open a connection, as native code sends it: with the fit, or with none. */
function openFailure(fit?: string): HostError {
  return receivedFailure({
    code: 'INVALID_ARGUMENT',
    message: DECODE_WORDS,
    user_action: fit === undefined ? 'nothing' : 'update',
    retry: 'configuration_change',
    ...(fit === undefined ? {} : { version_fit: fit })
  })
}

/** A refusal of the open in the host's own words, which the state ties to the releases by its fit. */
function openRefusal(): HostError {
  return receivedFailure({
    code: 'PERMISSION_DENIED',
    message: 'this device is not paired',
    user_action: 'nothing',
    retry: 'configuration_change'
  })
}

/** A refusal that asks for an update and carries no fit: the two releases do not explain it. */
function refusalAskingToUpdate(): HostError {
  return receivedFailure({
    code: 'INVALID_ARGUMENT',
    message: DECODE_WORDS,
    user_action: 'update',
    retry: 'configuration_change'
  })
}

/** The place as the shell hands it the connection, which the port's feed says. */
function showOnPort(port: HostPort): void {
  render(
    <AppProvider port={port}>
      <MobileSessionsOnPort
        surface="ios"
        onOpen={() => undefined}
        onOpenStarted={() => undefined}
        onOpenComputers={() => undefined}
      />
    </AppProvider>
  )
}

/** The place for one computer, `studio`, in use. */
function inUseAlone(row: HostRow = STUDIO): { readonly port: HostPort; readonly controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  controls.setHostInUse({ kind: 'paired', reference: row.reference, name: row.name })
  controls.setPairing({ hosts: [row] })
  return { port, controls }
}

/** Reads the list now, as the page does when it is shown again. */
function readAgain(): void {
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
}

/**
 * Fails the place's own read of its list, once the list has been read and the connection has settled,
 * and answers it. The failure stands for every reader (the reader that counts sessions asks too), so
 * no other read can take it, and the connection's key does not change after it: what the page holds
 * when this returns is what the failure left.
 */
async function failTheListRead(controls: FakeHostControls, words: string): Promise<void> {
  // A row that is drawn AND the first connection state taken in: a row read before the state came is
  // a row of the key `null`, which the state's arrival replaces.
  await waitFor(() => {
    expect(rowsStand()).toBe(true)
    expect(document.querySelector('[data-connection="true"]')).not.toBeNull()
  })
  controls.failSessionListsWith(words)
  const held = controls.hold('sessionList')
  readAgain()
  await waitFor(() => {
    expect(held.count).toBeGreaterThan(0)
  })
  await act(async () => {
    held.release()
    await Promise.resolve()
  })
}

/** Whether a row of the computer in use's own list stands. */
function rowsStand(): boolean {
  return document.querySelector('.pl-row[data-session]') !== null
}

/** The three forms say what is wrong and the one act, and none says more. */
const FORMS: readonly {
  readonly name: string
  readonly fit: VersionFit
  readonly row: HostRow
  readonly title: string
  readonly detail: string
}[] = [
  {
    name: 'older, to the owner, who is told the command to run on that computer',
    fit: 'older',
    row: STUDIO,
    title: 'studio needs a KalaReach update.',
    detail: 'Run kr host update there.'
  },
  {
    name: 'older, to a device that is not the owner, which is told to ask the owner',
    fit: 'older',
    row: { ...STUDIO, owner: false },
    title: 'studio needs a KalaReach update.',
    detail: 'Ask its owner.'
  },
  {
    name: 'newer, which is told to update the application',
    fit: 'newer',
    row: STUDIO,
    title: 'studio has a newer KalaReach than this app.',
    detail: 'Update this app when its update is out.'
  }
]

/** The title of the older form, which does not depend on who holds the device. */
const OLDER_TITLE = FORMS[0]?.title ?? ''
/** The acts of the older form, which only a row of the paired list tells apart. */
const OWNER_ACT = 'kr host update'
const GUEST_ACT = 'Ask its owner'

describe('the line for a failure that a difference of versions explains', () => {
  for (const form of FORMS) {
    // A read on the live connection gave an answer of a shape this build cannot read, and the two
    // versions explain it: the line stands at the place of the banner and the banner's words are gone.
    it(`says it for a list that cannot be read: ${form.name}`, async () => {
      const { port, controls } = inUseAlone(form.row)
      controls.failSessionListsByVersion(form.fit)
      controls.setUnreadContact(form.fit)
      showOnPort(port)
      const line = await screen.findByTestId('version-fit-line')
      expect(within(line).getByText(form.title)).toBeInTheDocument()
      expect(within(line).getByText(form.detail)).toBeInTheDocument()
      expect(screen.getAllByTestId('version-fit-line')).toHaveLength(1)
      // The banner's sentence, the host's own words and the generic advice to update are not beside it.
      const said = document.body.textContent ?? ''
      expect(said).not.toContain('They load again when your computer answers')
      expect(said).not.toContain('Could not load your sessions')
      expect(said).not.toContain(DECODE_WORDS)
      expect(said).not.toContain('their versions do not agree')
      // Only the owner is told the command.
      expect(said.includes(OWNER_ACT)).toBe(form.detail.includes(OWNER_ACT))
    })

    // The open of the computer in use gave an answer this build could not read, and the two versions
    // explain it: not connected, the reason, the contact and the fit in one revision, and the same line.
    it(`says it for an open that could not be read: ${form.name}`, async () => {
      const { port, controls } = inUseAlone(form.row)
      controls.setOpenUnread({ versionFit: form.fit })
      showOnPort(port)
      const line = await screen.findByTestId('version-fit-line')
      expect(within(line).getByText(form.title)).toBeInTheDocument()
      expect(within(line).getByText(form.detail)).toBeInTheDocument()
      expect(screen.getAllByTestId('version-fit-line')).toHaveLength(1)
      expect(screen.queryByTestId('host-unread-words')).toBeNull()
      expect(screen.queryByTestId('host-refusal-words')).toBeNull()
      expect(document.body.textContent).not.toContain('their versions do not agree')
    })
  }

  it('says it under a refusal of the open that the state ties to the versions', async () => {
    const { port, controls } = inUseAlone()
    controls.setConnected(false, 'refused')
    controls.setContact({ state: 'refused', refusal: openRefusal(), request: 'connection' })
    controls.setVersionFit('older')
    showOnPort(port)
    await waitFor(() => {
      expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OLDER_TITLE)
    })
    // One line: the refusal's own words and the advice to update do not stand beside it.
    expect(screen.queryByTestId('host-refusal-words')).toBeNull()
    expect(document.body.textContent).not.toContain('this device is not paired')
    expect(document.body.textContent).not.toContain('their versions do not agree')
  })

  // A guard: native code holds no fit over a live connection, so the stand-in is made to say one to
  // see that the page ignores it.
  it('says nothing of a fit that a held connection carries, which native code never gives', async () => {
    const { port, controls } = inUseAlone()
    controls.setVersionFit('older')
    showOnPort(port)
    await waitFor(() => {
      expect(rowsStand()).toBe(true)
    })
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
    expect(document.body.textContent).not.toContain('KalaReach')
  })

  it('stands under the heading of the computer in use where there are several', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.failSessionListsByVersion('older')
    showOnPort(port)
    const line = await screen.findByTestId('version-fit-line')
    const heading = screen.getByTestId('computer-heading')
    expect(heading).toHaveTextContent('studio')
    // The line follows the heading of the computer in use, and comes before the other computer's group.
    expect(heading.compareDocumentPosition(line) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    const group = document.querySelector('[data-computer="laptop-reference"]')
    expect(group).not.toBeNull()
    if (group !== null) expect(line.compareDocumentPosition(group) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(screen.getAllByTestId('version-fit-line')).toHaveLength(1)
    expect(line).toHaveTextContent(OLDER_TITLE)
  })

  it('says today’s words for a failure that carries no fit, and no line', async () => {
    const { port, controls } = inUseAlone()
    showOnPort(port)
    await failTheListRead(controls, 'the host could not list its sessions')
    // At once, in the turn the failure arrives: the connection did not change, so nothing drops it.
    expect(
      screen.getByText(/Could not load your sessions\. They load again when your computer answers\./)
    ).toBeInTheDocument()
    expect(document.body.textContent).toContain('the host could not list its sessions')
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
  })

  it('keeps the banner of a failed read while the connection stands, and takes it away at the next read that is answered', async () => {
    const { port, controls } = inUseAlone()
    showOnPort(port)
    await failTheListRead(controls, 'the host could not list its sessions')
    expect(screen.getByText(/Could not load your sessions\./)).toBeInTheDocument()
    // A real revision on the same connection leaves the failure where it is.
    const revisions = controls.connectionHistory().length
    act(() => {
      controls.setStillReaching('paired')
    })
    expect(controls.connectionHistory().length).toBeGreaterThan(revisions)
    expect(screen.getByText(/Could not load your sessions\./)).toBeInTheDocument()
    // The next read that is answered takes it away.
    controls.failSessionListsWith(null)
    readAgain()
    await waitFor(() => {
      expect(screen.queryByText(/Could not load your sessions\./)).toBeNull()
    })
    expect(rowsStand()).toBe(true)
  })

  it('says today’s words for a refusal of the open that carries no fit, with its advice to update', async () => {
    const { port, controls } = inUseAlone()
    controls.setConnected(false, 'refused')
    controls.setContact({ state: 'refused', refusal: refusalAskingToUpdate(), request: 'connection' })
    showOnPort(port)
    const words = await screen.findByTestId('host-refusal-words')
    expect(words.textContent).toContain(DECODE_WORDS)
    expect(words.textContent).toContain('Update this app or the host: their versions do not agree.')
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
  })

  // A guard: native code strips the fit from the refusal that a host record keeps, so a refused record
  // that carries one is a state it never gives; the page must still say nothing of it.
  it('says nothing of the fit that a refused record of another computer carries, which native code never gives', async () => {
    const { port, controls } = fakeHost()
    const refused: OtherHost = {
      reference: LAPTOP.reference,
      name: 'laptop',
      contact: { state: 'refused', refusal: openFailure('older'), request: 'connection' },
      inbox_epoch: 1
    }
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
      controls.setPairing({ hosts: [STUDIO, LAPTOP] })
      controls.setOtherHosts([refused])
    })
    showOnPort(port)
    const group = await waitFor(() => {
      const found = document.querySelector('[data-computer="laptop-reference"]')
      expect(found?.textContent).toContain(DECODE_WORDS)
      return found
    })
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
    expect(group?.textContent).not.toContain('KalaReach')
    expect(document.body.textContent).not.toContain(OWNER_ACT)
  })

  it('stops saying the fit of an earlier try at once when a later try has none', async () => {
    const { port, controls } = inUseAlone()
    controls.setOpenUnread({ versionFit: 'older' })
    showOnPort(port)
    await screen.findByTestId('version-fit-line')
    act(() => {
      controls.setOpenUnread({})
    })
    // In the same turn: no later read can be what removes it.
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
    expect(screen.getByTestId('host-unread-words').textContent).toBe("Could not read studio's answer.")
  })

  it('stops saying the line at once when the computer is read again', async () => {
    const { port, controls } = inUseAlone()
    controls.setOpenUnread({ versionFit: 'newer' })
    showOnPort(port)
    await screen.findByTestId('version-fit-line')
    act(() => {
      controls.setOpenUnread(null)
    })
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
    expect(screen.queryByTestId('host-unread-words')).toBeNull()
  })

  it('says nothing of the fit of a list that another computer failed to give', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [STUDIO, LAPTOP] })
    controls.failSessionListsByVersion('older')
    showOnPort(port)
    await screen.findByTestId('version-fit-line')
    // The laptop is taken into use, and its list reads: what the studio's list did is not its.
    act(() => {
      controls.failSessionListsByVersion(null)
      controls.setHostInUse({ kind: 'paired', reference: LAPTOP.reference, name: 'laptop' })
    })
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
    expect(document.body.textContent).not.toContain('KalaReach')
  })
})

// A failure belongs to the connection that gave it: a connection that replaces it drops the failure
// at once, and a failure that arrives late from the replaced one is dropped. The rows that were read
// stay, as they do at a replacement today.
describe('a failure and the connection that gave it', () => {
  it('goes in the same turn as the connection that gave it is replaced', async () => {
    const { port, controls } = inUseAlone()
    showOnPort(port)
    // The connection has settled and the line is the failure of a read made under it.
    await waitFor(() => {
      expect(rowsStand()).toBe(true)
    })
    controls.failSessionListsByVersion('older')
    readAgain()
    await screen.findByTestId('version-fit-line')
    act(() => {
      controls.failSessionListsByVersion(null)
      controls.replaceConnection()
    })
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
    expect(document.body.textContent).not.toContain('KalaReach')
  })

  for (const replaced of [false, true]) {
    it(`${replaced ? 'is dropped when it comes late from a replaced connection' : 'shows when it comes from the connection that stands'}`, async () => {
      const { port, controls } = inUseAlone()
      showOnPort(port)
      await waitFor(() => {
        expect(rowsStand()).toBe(true)
        expect(document.querySelector('[data-connection="true"]')).not.toBeNull()
      })
      // A read is on its way when the failure is decided, and is answered only when the test says.
      controls.failSessionListsByVersion('older')
      const held = controls.hold('sessionList')
      readAgain()
      await waitFor(() => {
        expect(held.count).toBe(1)
      })
      if (replaced) {
        // The host captures each failure when asked. Give the replacement a distinct answer.
        controls.failSessionListsByVersion('newer')
        act(() => {
          controls.replaceConnection()
        })
        await waitFor(() => expect(held.count).toBe(2))
        expect(rowsStand()).toBe(true)
        expect(document.querySelector('.pl-row[data-session] .pl-meta')).toBeNull()
        expect(document.querySelector('.pl-row[data-session] .pl-status')).toBeNull()
      }
      await act(async () => held.answer(0))
      expect(screen.queryAllByTestId('version-fit-line')).toHaveLength(replaced ? 0 : 1)
      expect(rowsStand()).toBe(true)
      await act(async () => held.release())
      expect(screen.getByTestId('version-fit-line')).toHaveTextContent(
        replaced ? 'studio has a newer KalaReach than this app.' : OLDER_TITLE
      )
      expect(rowsStand()).toBe(true)
    })
  }

  // The stand-in's number of a connection moves at every connection installed, as native code's does:
  // a loss and then a connection to the same computer is another connection, so the failure of the
  // earlier one is not shown again while the read of the new one is still out.
  it('does not show the failure of an earlier connection again after a loss and a connection to the same computer', async () => {
    const { port, controls } = inUseAlone()
    showOnPort(port)
    await failTheListRead(controls, 'the host could not list its sessions')
    expect(screen.getByText(/Could not load your sessions\./)).toBeInTheDocument()
    act(() => {
      controls.setConnected(false)
    })
    controls.failSessionListsWith(null)
    const held = controls.hold('sessionList')
    act(() => {
      controls.setConnected(true)
    })
    await waitFor(() => {
      expect(held.count).toBeGreaterThan(0)
    })
    // The read of the new connection is held, so nothing it answers can be what removes the banner.
    expect(screen.queryByText(/Could not load your sessions\./)).toBeNull()
  })

  // A read that is asked after a new state reached the feed and before the page committed it belongs
  // to the new connection: the replacement and the read are one turn of the page, so the page has not
  // yet drawn the state that the feed already holds.
  it('takes the identity of the feed’s latest state for a read asked before the page committed it', async () => {
    const { port, controls } = inUseAlone()
    showOnPort(port)
    await waitFor(() => {
      expect(rowsStand()).toBe(true)
      expect(document.querySelector('[data-connection="true"]')).not.toBeNull()
    })
    controls.failSessionListsByVersion('older')
    const held = controls.hold('sessionList')
    act(() => {
      controls.replaceConnection()
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(held.count).toBeGreaterThan(0)
    })
    await act(async () => {
      held.release()
      await Promise.resolve()
    })
    expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OLDER_TITLE)
  })
})

// Where a line and the list's own banner would both stand, the line stands alone: the computer
// answered, so the banner's sentence that the sessions load again when it answers is false.
describe('the line stands alone', () => {
  it('shows one line and no banner for a computer whose answer could not be read and whose list failed with no fit', async () => {
    const { port, controls } = inUseAlone()
    // A read on the live connection could not be read, and it failed with no fit to explain it.
    controls.setUnreadContact()
    showOnPort(port)
    await failTheListRead(controls, 'the host could not list its sessions')
    expect(screen.getByTestId('host-unread-words').textContent).toBe("Could not read studio's answer.")
    const said = document.body.textContent ?? ''
    expect(said).not.toContain('Could not load your sessions')
    expect(said).not.toContain('They load again when your computer answers')
    expect(said).not.toContain('the host could not list its sessions')
    // The failure was read and is held: where the line goes, the banner is the failure's own words.
    act(() => {
      controls.setContact(null)
    })
    expect(screen.getByText(/Could not load your sessions\./)).toBeInTheDocument()
    expect(screen.queryByTestId('host-unread-words')).toBeNull()
  })
})

// Whether this device owns a computer is known only from a row of the paired list that was read.
describe('the act of the older form and who owns the computer', () => {
  /** No act of either kind is said. */
  function noAct(): void {
    const said = document.body.textContent ?? ''
    expect(said).not.toContain(OWNER_ACT)
    expect(said).not.toContain(GUEST_ACT)
  }

  // The older line never waits: its title shows at once, and its act arrives with the paired list.
  it('shows the older title at once while the paired list is still being read, and then the act of the row', async () => {
    const { port, controls } = inUseAlone()
    const release = controls.holdPairingView()
    controls.setOpenUnread({ versionFit: 'older' })
    showOnPort(port)
    await screen.findByTestId('in-use-state')
    expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OLDER_TITLE)
    noAct()
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OWNER_ACT)
    })
    expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OLDER_TITLE)
  })

  // A failed list read, no rows, an older fit and the paired list held: the place says the title and
  // not the banner of the list, which says that the sessions load again when the computer answers.
  it('shows the older title and not the list banner for a failed read with no rows while the paired list is held', async () => {
    const { port, controls } = inUseAlone()
    const release = controls.holdPairingView()
    controls.failSessionListsByVersion('older')
    const held = controls.hold('sessionList')
    showOnPort(port)
    await waitFor(() => {
      expect(document.querySelector('[data-connection="true"]')).not.toBeNull()
    })
    await act(async () => {
      await new Promise((resolve) => {
        setTimeout(resolve, 0)
      })
    })
    await waitFor(() => {
      expect(held.count).toBeGreaterThan(0)
    })
    await act(async () => {
      held.release()
      await Promise.resolve()
    })
    expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OLDER_TITLE)
    expect(rowsStand()).toBe(false)
    expect(screen.queryByText(/Could not load your sessions\./)).toBeNull()
    noAct()
    await act(async () => {
      release()
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OWNER_ACT)
    })
    expect(screen.queryByText(/Could not load your sessions\./)).toBeNull()
  })

  it('says the act of the row of a device that is not the owner', async () => {
    const { port, controls } = inUseAlone({ ...STUDIO, owner: false })
    controls.setOpenUnread({ versionFit: 'older' })
    showOnPort(port)
    const line = await screen.findByTestId('version-fit-line')
    expect(line).toHaveTextContent(GUEST_ACT)
    expect(document.body.textContent).not.toContain(OWNER_ACT)
  })

  it('says the title alone where the paired list cannot be read', async () => {
    const { port, controls } = inUseAlone()
    controls.failPairingRecords()
    controls.setOpenUnread({ versionFit: 'older' })
    showOnPort(port)
    await waitFor(() => {
      expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OLDER_TITLE)
    })
    noAct()
  })

  it('says the title alone where the paired list holds no row for this computer', async () => {
    const { port, controls } = fakeHost()
    controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
    controls.setPairing({ hosts: [LAPTOP] })
    controls.setOpenUnread({ versionFit: 'older' })
    showOnPort(port)
    await waitFor(() => {
      expect(screen.getByTestId('version-fit-line')).toHaveTextContent(OLDER_TITLE)
    })
    noAct()
  })

  it('does not wait for the paired list to say that the computer is newer, whose act is the same for everybody', async () => {
    const { port, controls } = inUseAlone()
    controls.holdPairingView()
    controls.setOpenUnread({ versionFit: 'newer' })
    showOnPort(port)
    const line = await screen.findByTestId('version-fit-line')
    expect(line).toHaveTextContent('studio has a newer KalaReach than this app.')
    expect(line).toHaveTextContent('Update this app when its update is out.')
  })
})

/** The other computer, `laptop`, whose visit found an answer that this build could not read. */
function unreadLaptop(versionFit?: VersionFit): OtherHost {
  return {
    reference: LAPTOP.reference,
    name: 'laptop',
    contact: versionFit === undefined ? { state: 'unread' } : { state: 'unread', version_fit: versionFit },
    inbox_epoch: 1
  }
}

describe('a computer whose answer could not be read', () => {
  // The two releases do not explain it, so there is no act to name: one line, and nothing else.
  it('says one line that names the computer, where no fit explains it', async () => {
    const { port, controls } = inUseAlone()
    controls.setOpenUnread({})
    showOnPort(port)
    const words = await screen.findByTestId('host-unread-words')
    expect(words.textContent).toBe("Could not read studio's answer.")
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
    expect(document.body.textContent).not.toContain('KalaReach')
    expect(document.body.textContent).not.toContain(OWNER_ACT)
    expect(document.body.textContent).not.toContain('Update this app')
    expect(document.body.textContent).not.toContain('Ask its owner')
  })

  it('is never drawn as lost or as being reached again', async () => {
    const { port, controls } = inUseAlone({ ...STUDIO, in_contact: false })
    controls.setOpenUnread({})
    showOnPort(port)
    await screen.findByTestId('host-unread-words')
    const said = document.body.textContent ?? ''
    expect(said).not.toContain('Offline')
    expect(said).not.toContain('out of contact')
    expect(said).not.toContain('Reaching')
    expect(screen.queryAllByTestId('status-pill')).toEqual([])
  })

  // The line with no act is drawn by the component that draws the line of a fit, with a title and no
  // detail, so a reader is told of it as they are told of the others and not met only by navigation.
  it('is drawn by the component of the line of a fit, with its title and no detail', async () => {
    const { port, controls } = inUseAlone()
    controls.setOpenUnread({})
    showOnPort(port)
    const words = await screen.findByTestId('host-unread-words')
    const banner = words.querySelector('.banner')
    expect(banner).not.toBeNull()
    expect(banner?.querySelector('strong')?.textContent).toBe("Could not read studio's answer.")
    expect(banner?.textContent).toBe("Could not read studio's answer.")
  })

  it('says its line for another computer under that computer’s heading, naming that computer', async () => {
    const { port, controls } = fakeHost()
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
      controls.setPairing({ hosts: [STUDIO, LAPTOP] })
      controls.setOtherHosts([unreadLaptop()])
    })
    showOnPort(port)
    const group = await waitFor(() => {
      const found = document.querySelector('[data-computer="laptop-reference"]')
      expect(found?.textContent).toContain("Could not read laptop's answer.")
      return found as HTMLElement
    })
    expect(within(group).getByRole('heading', { level: 2 })).toHaveTextContent('laptop')
    expect(screen.queryByTestId('version-fit-line')).toBeNull()
    expect(document.body.textContent).not.toContain("studio's answer")
  })

  for (const form of FORMS) {
    it(`says the line of its fit for another computer, naming that computer: ${form.name}`, async () => {
      const { port, controls } = fakeHost()
      const laptop: HostRow = { ...LAPTOP, owner: form.row.owner }
      act(() => {
        controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
        controls.setPairing({ hosts: [STUDIO, laptop] })
        controls.setOtherHosts([unreadLaptop(form.fit)])
      })
      showOnPort(port)
      const group = await waitFor(() => {
        const found = document.querySelector<HTMLElement>('[data-computer="laptop-reference"]')
        expect(found?.textContent).toContain('KalaReach')
        return found as HTMLElement
      })
      const line = within(group).getByTestId('version-fit-line')
      expect(within(line).getByText(form.title.replace('studio', 'laptop'))).toBeInTheDocument()
      expect(within(line).getByText(form.detail.replace('studio', 'laptop'))).toBeInTheDocument()
      // It is the laptop's line and no other: the computer in use says nothing.
      expect(screen.getAllByTestId('version-fit-line')).toHaveLength(1)
      expect(document.body.textContent).not.toContain('studio has')
    })
  }

  it('says its own line for each computer, where two computers differ in what explains them', async () => {
    const { port, controls } = fakeHost()
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
      controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, owner: false }] })
      controls.setOtherHosts([unreadLaptop('newer')])
      controls.failSessionListsByVersion('older')
    })
    showOnPort(port)
    const group = await waitFor(() => {
      const found = document.querySelector<HTMLElement>('[data-computer="laptop-reference"]')
      expect(found?.textContent).toContain('laptop has a newer KalaReach than this app.')
      return found as HTMLElement
    })
    // The studio's own list failed by an older release, to its owner; the laptop's visit says a newer one.
    const lines = screen.getAllByTestId('version-fit-line')
    expect(lines).toHaveLength(2)
    expect(within(group).getByTestId('version-fit-line')).toHaveTextContent('Update this app when its update is out.')
    const studio = lines.find((each) => !group.contains(each))
    expect(studio).toHaveTextContent('studio needs a KalaReach update.')
    expect(studio).toHaveTextContent('Run kr host update there.')
    expect(group.textContent).not.toContain('needs a KalaReach update')
    expect(group.textContent).not.toContain(OWNER_ACT)
  })

  it('is not drawn as offline for another computer that the pairing list holds as out of contact', async () => {
    const { port, controls } = fakeHost()
    act(() => {
      controls.setHostInUse({ kind: 'paired', reference: STUDIO.reference, name: 'studio' })
      controls.setPairing({ hosts: [STUDIO, { ...LAPTOP, in_contact: false }] })
      controls.setOtherHosts([unreadLaptop()])
    })
    showOnPort(port)
    const group = await waitFor(() => {
      const found = document.querySelector<HTMLElement>('[data-computer="laptop-reference"]')
      expect(found?.textContent).toContain("Could not read laptop's answer.")
      return found as HTMLElement
    })
    // The laptop's group has no pill and no word of loss; the rows of the studio keep their own.
    expect(within(group).queryByTestId('status-pill')).toBeNull()
    expect(group.textContent).not.toContain('Offline')
  })
})

describe('what the page takes in of a failure that carries a fit', () => {
  it('keeps the fit and leaves out the generic advice to update', () => {
    const older = openFailure('older')
    expect(failureVersionFit(older)).toBe('older')
    expect(failureMessage(older)).toBe(DECODE_WORDS)
    expect(failureVersionFit(openFailure('newer'))).toBe('newer')
  })

  it('keeps today’s line for a failure that carries none', () => {
    const none = openFailure()
    expect(failureVersionFit(none)).toBeNull()
    expect(failureMessage(none)).toBe(DECODE_WORDS)
  })

  it('keeps the advice to update for a failure that asks for one and carries no fit', () => {
    const asks = receivedFailure({
      code: 'INVALID_ARGUMENT',
      message: DECODE_WORDS,
      user_action: 'update',
      retry: 'configuration_change'
    })
    expect(failureVersionFit(asks)).toBeNull()
    expect(failureMessage(asks)).toBe(`${DECODE_WORDS}. Update this app or the host: their versions do not agree.`)
  })

  it('reads a fit that says nothing as none', () => {
    const odd = (fit: string): HostError =>
      receivedFailure({
        code: 'INVALID_ARGUMENT',
        message: DECODE_WORDS,
        user_action: 'update',
        retry: 'configuration_change',
        version_fit: fit
      })
    expect(failureVersionFit(odd('same'))).toBeNull()
    expect(failureVersionFit(odd('unknown'))).toBeNull()
    expect(failureMessage(odd('same'))).toContain('their versions do not agree')
  })
})
