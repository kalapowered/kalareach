/**
 * The sync service and recovery, in the Account sheet and on a phone.
 *
 * The sync service is a setting of its own, shown with a way to change it. Recovery is offered on
 * a desktop: it turns on, shows what stops it and what to do about that, settles a write that got
 * no answer, and saves the kit where the platform's dialog put it. The page never holds the seed,
 * the locator or a token, so nothing here can show one. The assertions are on the state each card
 * reports, the controls it offers and the one fact a person needs (a host), not on whole sentences.
 */

import { describe, expect, it } from 'vitest'
import { act, isInaccessible, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { App } from '../src/App'
import { AppProvider } from '../src/app/state'
import { fakeHost } from '../src/host/fake'
import type {
  RecoveryArchive,
  RecoveryHost,
  RecoveryPairing,
  RecoveryView
} from '../src/host/port'
import { MobileApp } from '../src/mobile/MobileApp'
import * as recoveryWords from '../src/model/recovery'
import { describeArchive, describeRestoreCommand } from '../src/model/recovery'
import { PURCHASE_WORDS } from './purchase-words'
import { readAloud, shown } from './live-regions'
import { technicalWordText } from './technical-word-text'

const SIGNED_IN = {
  state: 'signed_in',
  email: 'sam@example.com',
  name: null,
  usage_readable: false,
  machines_readable: false,
  generation: 'aaaa',
  mark: 'ab'.repeat(32),
  outcome: null
} as const

async function openSheet() {
  const person = userEvent.setup()
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port} initialPlace={{ view: 'attention' }}>
      <App />
    </AppProvider>
  )
  await person.click(screen.getByRole('button', { name: /^Account/ }))
  const sheet = await screen.findByRole('dialog', { name: 'Account' })
  return { person, controls, sheet, port }
}

describe('the sync service setting', () => {
  it('is the managed service until another is chosen, and a refused choice leaves it', async () => {
    const { person, sheet } = await openSheet()
    expect(await within(sheet).findByTestId('sync-service')).toHaveTextContent('reach.kala.to')
    // A screen reader says the address as words, and does not read the written form.
    expect(isInaccessible(within(sheet).getByText('reach dot kala dot to'))).toBe(false)
    expect(isInaccessible(within(sheet).getByTestId('sync-service'))).toBe(true)

    await person.click(within(sheet).getByTestId('change-sync-service'))
    const input = within(sheet).getByLabelText('Sync service')
    expect(input).toHaveValue('https://reach.kala.to')

    await person.clear(input)
    await person.type(input, 'http://sync.example')
    await person.click(within(sheet).getByTestId('save-sync-service'))
    // The refusal is said in the card's status line, the choice stands, and focus stays in the
    // field to correct, marked invalid and described by that line.
    const status = within(sheet).getByTestId('sync-status')
    await waitFor(() => {
      expect(status).toHaveTextContent('https')
    })
    expect(input).toHaveFocus()
    expect(input).toHaveAttribute('aria-invalid', 'true')
    expect(input).toHaveAttribute('aria-describedby', status.id)
    expect(within(sheet).getByTestId('sync-service')).toHaveTextContent('reach.kala.to')
    expect(within(sheet).getByLabelText('Sync service')).toBeInTheDocument()

    await person.clear(input)
    await person.type(input, 'https://sync.example/')
    await person.click(within(sheet).getByTestId('save-sync-service'))
    await waitFor(() => {
      expect(within(sheet).getByTestId('sync-service')).toHaveTextContent('sync.example')
    })
    // The status line, a live region, says the choice with the address as words, and a screen
    // reader reads no dotted form in it.
    expect(readAloud(within(sheet).getByTestId('sync-status'))).toBe(
      'This device uses sync dot example as its sync service. This device now uses sync dot example as its sync service.'
    )
    expect(within(sheet).queryByLabelText('Sync service')).toBeNull()
    expect(within(sheet).getByTestId('sync-status')).toHaveFocus()
  })

  it('is shown on a phone, which offers no recovery', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: 'Settings' }))
    const sheet = await screen.findByRole('dialog', { name: 'Settings' })
    await person.click(within(sheet).getByRole('button', { name: 'Advanced' }))
    await person.click(within(sheet).getByRole('button', { name: 'Sync service' }))
    const page = await screen.findByTestId('sync-service')
    expect(await within(page).findByTestId('sync-service-address')).toHaveTextContent('reach.kala.to')
    expect(screen.queryByTestId('recovery')).toBeNull()
  })
})

/* ---- The host that holds an archive back, in the words the page says of it ------------------------ */

/** The mark a host of these cases has. */
const MARK = '3fa9-1c07-b2e4-77ab'

/** The three forms a host has in a sentence: named, listed with no name, and no longer listed. */
const HOST_FORMS: readonly {
  readonly label: string
  readonly host: RecoveryHost
  /** The host as a clause names it, with its mark. */
  readonly who: string
  /** The host as the command's sentence points at it. */
  readonly short: string
  /** The sentence that sends the person to the host. */
  readonly look: string
}[] = [
  {
    label: 'a named host',
    host: { mark: MARK, name: 'kitchen-pc', listed: true },
    who: `kitchen-pc (mark ${MARK})`,
    short: 'kitchen-pc',
    look: 'Look at the backup status on kitchen-pc first.'
  },
  {
    label: 'a host that gave no name',
    host: { mark: MARK, name: null, listed: true },
    who: `your host (mark ${MARK})`,
    short: 'your host',
    look: 'Look at the backup status on your host first.'
  },
  {
    label: 'a host this device no longer lists',
    host: { mark: MARK, name: null, listed: false },
    who: `a host that this device no longer lists (mark ${MARK})`,
    short: 'that host',
    look: "Look at that host's own backup status first."
  }
]

/** A report that holds a generation back: the service offers 3 and the host reported 9. */
const HELD_BACK = (who: string, look: string): string =>
  `Archive 0a1b2c3d: the service offers generation 3, but ${who} reported generation 9 of this archive when this device asked, so generation 3 is not offered. Either the service does not show the newest backup, or ${who} reported a generation that it did not publish. ${look}`

/** A host's report and the recovery bundle name different backups for one generation. */
const DISAGREE = (who: string, look: string): string =>
  `Archive 0a1b2c3d: ${who} and the recovery bundle name different backups for generation 9, so generation 9 is not offered. ${look}`

/** The service offers a generation for which the host reported another backup. */
const ANOTHER_BACKUP = (who: string, look: string): string =>
  `Archive 0a1b2c3d: the service offers generation 9, but ${who} reported another backup as generation 9 when this device asked, so it is not offered. ${look}`

/** The way that exists under each of those sentences. */
const THE_WAY = (short: string): string =>
  `On a host computer, kr backup restore restores under the recovery bundle's own record only, and it does not use what ${short} reported. It checks the publication's writer and signature, the hashes of the manifest and of every object, and the bundle's record; with --accept-older N it restores that one older generation if the recovery bundle records a checkpoint for the archive, and refuses, saying there is nothing to accept past, if it records none. When you confirm its plan it writes the files. It then records the generation it restored as the recovery bundle's checkpoint for the archive, unless the bundle already holds a higher one (as after an older generation that you accepted) or the restore read an offline copy, which records nothing; if the checkpoint cannot be saved it says so and leaves the restored files in place.`

/** An archive the service offers no generation of, for the reason given in `fields`. */
function withheldArchive(suffix: string, fields: Partial<RecoveryArchive>): RecoveryArchive {
  return {
    archive_id: `0a1b2c3d-0000-4000-8000-0000000000${suffix}`,
    generation: null,
    published_at_ms: null,
    withheld: 'nothing',
    held_generation: null,
    checkpoint_generation: null,
    host: null,
    pairing: 'none',
    ...fields
  }
}

/** An archive the service offers at generation `generation`, with the standing `pairing`. */
function offeredArchive(
  suffix: string,
  generation: string,
  pairing: RecoveryPairing
): RecoveryArchive {
  return {
    archive_id: `0a1b2c3d-0000-4000-8000-0000000000${suffix}`,
    generation,
    published_at_ms: Date.UTC(2026, 9, 12),
    withheld: null,
    held_generation: null,
    checkpoint_generation: null,
    host: null,
    pairing
  }
}

/** The line the list says of the archive that `suffix` names, as the text a person reads. */
function lineOf(recovery: HTMLElement, suffix: string): string | null {
  const copy = within(recovery).getByTestId(`recovery-copy-0a1b2c3d-0000-4000-8000-0000000000${suffix}`)
  return copy.closest('li')?.querySelector('.account-lead')?.textContent ?? null
}

/** The way beneath that archive's line, or null when it has none. */
function wayOf(recovery: HTMLElement, suffix: string): string | null {
  return (
    within(recovery).queryByTestId(`recovery-way-0a1b2c3d-0000-4000-8000-0000000000${suffix}`)
      ?.textContent ?? null
  )
}

/** The note under the archive that `suffix` names that says its standing is owed, or null when it has none. */
function standingOf(recovery: HTMLElement, suffix: string): string | null {
  return (
    within(recovery).queryByTestId(`recovery-standing-0a1b2c3d-0000-4000-8000-0000000000${suffix}`)
      ?.textContent ?? null
  )
}

/** The note for an offered archive that no host's checkpoint covers yet: a host owes this device one. */
const OWED =
  'This device does not yet hold a backup checkpoint from a host it owns, because the host has not answered, its answer could not be checked or saved, or the host runs a version that cannot answer. It asks that host again while the host is in contact. Until a checkpoint arrives, this device cannot tell whether the service offers an older backup of this archive than a host published.'

/** What the page says of an offline copy that has been saved, before anything about the standing. */
const COPY_SAVED = 'Offline copy saved. It opens only with the kit.'

/** What it adds once a copy of an archive is saved while the archive's standing is owed. */
const EXPORT_OWED =
  "This device holds no backup checkpoint from a host it owns for this archive, so it did not check the copy's generation against one."

/** The note that the list says once, above the archives, when every offered archive is owed, or null. */
function standingAbove(recovery: HTMLElement): string | null {
  return within(recovery).queryByTestId('recovery-standing')?.textContent ?? null
}

/** How many notes of the standing the card holds, wherever they stand. */
function standingNotes(recovery: HTMLElement): number {
  return recovery.querySelectorAll('[data-testid^="recovery-standing"]').length
}

/**
 * Presses "Save a copy" on the row that `suffix` names (`bundle` for the recovery bundle alone) and
 * returns the line the page says once the copy is saved. A step clears the line when it starts, so
 * the line that is there once it is not empty is the step's own.
 */
async function savedCopy(
  person: ReturnType<typeof userEvent.setup>,
  recovery: HTMLElement,
  suffix: string
): Promise<string | null> {
  const id = suffix === 'bundle' ? 'bundle' : `0a1b2c3d-0000-4000-8000-0000000000${suffix}`
  await person.click(within(recovery).getByTestId(`recovery-copy-${id}`))
  const said = () => within(recovery).queryByTestId('recovery-said')?.textContent ?? null
  await waitFor(() => {
    expect(said()).not.toBeNull()
  })
  return said()
}

/** What the recovery page's sentences must not say. */
const BANNED_WORDS: readonly RegExp[] = [
  /two claimants/i,
  /second host/i,
  /same backup/i,
  /forg(et|ot)/i,
  /has lost/i
]

/** The banned words a sentence holds, with each host name in `names` taken out first: a name is the host's own text. */
function bannedIn(sentence: string, names: readonly string[]): string[] {
  let rest = sentence
  for (const name of names) rest = rest.split(name).join(' ')
  return BANNED_WORDS.filter((pattern) => pattern.test(rest)).map(String)
}

describe('recovery', () => {
  it('turns on, then saves the kit where the dialog put it, with focus on the result each time', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    expect(recovery).toHaveAttribute('data-state', 'off')
    expect(within(recovery).queryByTestId('recovery-save-kit')).toBeNull()

    await person.click(within(recovery).getByTestId('recovery-turn-on'))
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    expect(controls.recovery.turnedOn).toBe(1)
    expect(within(recovery).getByTestId('recovery-status')).toHaveTextContent('reach.kala.to')
    // The live region says where the bundle is kept as words, and a screen reader reads no dotted form.
    expect(readAloud(within(recovery).getByTestId('recovery-status'))).toContain(
      'The bundle is kept at reach dot kala dot to.'
    )
    expect(readAloud(within(recovery).getByTestId('recovery-status'))).not.toContain('reach.kala.to')
    expect(within(recovery).queryByTestId('recovery-turn-on')).toBeNull()
    // The pressed control is gone, so focus is on the line that says what happened.
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-status')).toHaveFocus()
    })

    await person.click(within(recovery).getByTestId('recovery-save-kit'))
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-said')).toBeInTheDocument()
    })
    expect(controls.recovery.kitsSaved).toEqual(['/tmp/kalareach-recovery-kit.txt'])
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-status')).toHaveFocus()
    })
  })

  it('says what stops it, and offers only what mends that', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')

    // The view is read again when the account's standing changes.
    act(() => {
      controls.recovery.set({ blocker: { reason: 'signed_out' } })
      controls.account.set({ state: 'signed_out', outcome: 'signed_out' })
    })
    expect(await within(recovery).findByTestId('recovery-blocker')).toHaveAttribute(
      'data-reason',
      'signed_out'
    )
    expect(within(recovery).queryByRole('button')).toBeNull()

    act(() => {
      controls.recovery.set({ blocker: { reason: 'needs_sign_in' } })
      controls.account.set(SIGNED_IN)
    })
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-blocker')).toHaveAttribute(
        'data-reason',
        'needs_sign_in'
      )
    })
    expect(within(recovery).queryByTestId('recovery-turn-on')).toBeNull()
    await person.click(within(recovery).getByTestId('recovery-sign-in'))
    expect(controls.recovery.signedInForRecovery).toBe(1)
    act(() => {
      controls.account.finishSignIn({ ...SIGNED_IN, generation: 'bbbb', mark: 'ab'.repeat(32) })
      controls.recovery.set({ blocker: null })
    })
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-turn-on')).toBeInTheDocument()
    })
    // The account card follows the sign-in from the browser back to its own status line, and
    // recovery leaves focus there.
    const accountPanel = within(sheet).getByTestId('account-panel')
    await waitFor(() => {
      expect(within(accountPanel).getByRole('status')).toHaveFocus()
    })
    expect(within(recovery).getByTestId('recovery-status')).not.toHaveFocus()

    act(() => {
      controls.recovery.set({
        blocker: { reason: 'wrong_service', sync_service: 'sync.example', account: 'reach.kala.to' }
      })
      controls.account.set({ ...SIGNED_IN, generation: 'cccc', mark: 'ab'.repeat(32) })
    })
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-blocker')).toHaveAttribute(
        'data-reason',
        'wrong_service'
      )
    })
    // With no record of a bundle, both services are named, so the person knows which setting to
    // change and to what.
    const words = within(recovery).getByTestId('recovery-blocker')
    expect(words).toHaveTextContent('sync.example')
    expect(words).toHaveTextContent('reach.kala.to')
    expect(shown(words)).toMatch(/change the setting to reach\.kala\.to/i)
    expect(readAloud(words)).toContain('names sync dot example, which is not the service this device is signed in to (reach dot kala dot to)')
    expect(readAloud(words)).toContain('Change the setting to reach dot kala dot to to use recovery.')
    expect(within(recovery).queryByRole('button')).toBeNull()

    // With a record of a bundle, the service is the one the record names, which the setting cannot
    // move: both services are named, and the person is not asked to change the setting.
    act(() => {
      controls.recovery.set({
        state: 'unfinished',
        kept_at: 'sync.example',
        blocker: { reason: 'wrong_service', sync_service: 'sync.example', account: 'reach.kala.to' }
      })
      controls.account.set({ ...SIGNED_IN, generation: 'dddd' })
    })
    await waitFor(() => {
      expect(shown(within(recovery).getByTestId('recovery-blocker'))).toContain(
        'names sync.example as the service for its bundle'
      )
    })
    const kept = within(recovery).getByTestId('recovery-blocker')
    expect(kept).toHaveTextContent('reach.kala.to')
    expect(readAloud(kept)).toContain('names sync dot example as the service for its bundle')
    expect(readAloud(kept)).toContain('signed in to reach dot kala dot to,')
    // The note that the bundle stays where its kit points is a sentence of the same region.
    expect(readAloud(within(recovery).getByTestId('recovery-stays-at'))).toBe(
      'Recovery stays at sync dot example, where its kit points. Choosing another sync service does not move it.'
    )
    expect(shown(kept)).toContain('until this device is signed in to sync.example')
    // The old instructions, in either form, are not among the words: the setting cannot move a
    // record, so neither a change of it nor a choice of the account's service is asked for.
    expect(kept).not.toHaveTextContent(/change the setting/i)
    expect(kept).not.toHaveTextContent(/change the sync service/i)
    expect(kept).not.toHaveTextContent(/choose/i)
    expect(kept).not.toHaveTextContent(/as the sync service/i)
    expect(kept).not.toHaveTextContent(/setting names/i)
    expect(within(recovery).queryByRole('button')).toBeNull()
  })

  it('settles a write that got no answer, and offers no kit until it is settled', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'unsettled', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'unsettled')
    })
    expect(within(recovery).queryByTestId('recovery-save-kit')).toBeNull()
    await person.click(within(recovery).getByTestId('recovery-settle'))
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    expect(controls.recovery.settled).toBe(1)
    // The pressed control is gone, so focus is on the line that says what happened.
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-status')).toHaveFocus()
    })
  })

  it('ends as settled when the backend settled the write before the person pressed Settle it', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'unsettled', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'unsettled')
    })
    // A step ended the write after the card was read and before the person pressed the control,
    // and the card was not told: the backend answers with where recovery stands now.
    act(() => {
      controls.recovery.set({ state: 'on' })
    })
    expect(recovery).toHaveAttribute('data-state', 'unsettled')
    await person.click(within(recovery).getByTestId('recovery-settle'))
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    expect(controls.recovery.settled).toBe(1)
    expect(within(sheet).queryByRole('alert')).toBeNull()
    // A settle that found nothing outstanding is no failure: the card says nothing went wrong, in
    // the line where it shows a failure.
    expect(within(recovery).queryByTestId('recovery-said')).toBeNull()
  })

  it('shows what a step that ended by itself left, with no action of the person', async () => {
    const { controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'unsettled', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'unsettled')
    })
    act(() => {
      controls.recovery.changeByItself({ state: 'on' })
    })
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    expect(controls.recovery.settled).toBe(0)
  })

  it('takes the failure line away when a step that ended by itself changes where recovery stands', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    const lost =
      'the service named for the recovery bundle did not answer the write to it, so it is not known whether it landed. Settle it before anything else is written'
    controls.recovery.loseNextTurnOn(lost)
    await person.click(within(recovery).getByTestId('recovery-turn-on'))
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'unsettled')
    })
    expect(within(recovery).getByTestId('recovery-said')).toHaveTextContent(lost)

    // A read the person did not ask for that finds recovery standing where it did keeps the line.
    act(() => {
      controls.recovery.changeByItself({ kept_at: 'elsewhere.example' })
    })
    await within(recovery).findByTestId('recovery-stays-at')
    expect(recovery).toHaveAttribute('data-state', 'unsettled')
    expect(within(recovery).getByTestId('recovery-said')).toHaveTextContent(lost)

    // The step the lost write wanted ended it by itself, and the card was told: it stands at on, and
    // a line that says to settle the write first would no longer agree with it.
    act(() => {
      controls.recovery.changeByItself({ state: 'on' })
    })
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    expect(within(recovery).queryByTestId('recovery-said')).toBeNull()
  })

  it('covers the host on this computer, says why it cannot, and replaces a setup only on a second, confirmed choice', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    expect(await within(recovery).findByTestId('recovery-host-help')).toBeInTheDocument()
    expect(within(recovery).queryByTestId('recovery-replace-host')).toBeNull()

    // A host set up under another kit is left as it is: the card says so, names that kit, and
    // offers the replacement as a second step, which asks before it does anything.
    controls.recovery.coverHostAnswers({
      state: 'left',
      why: { reason: 'other_kit', host_fingerprint: 'CCCC-DDDD' }
    })
    await person.click(within(recovery).getByTestId('recovery-cover-host'))
    const said = await within(recovery).findByTestId('recovery-host')
    expect(said).toHaveAttribute('data-state', 'left')
    expect(said).toHaveTextContent('CCCC-DDDD')
    expect(said).toHaveTextContent('Nothing was changed')
    expect(controls.recovery.hostCovers).toEqual([{ replace: false }])

    await person.click(within(recovery).getByTestId('recovery-replace-host'))
    expect(within(recovery).getByTestId('recovery-replace-warning')).toBeInTheDocument()
    expect(controls.recovery.hostCovers).toHaveLength(1)
    // Leaving it as it is sends nothing.
    await person.click(within(recovery).getByTestId('recovery-replace-cancel'))
    expect(within(recovery).queryByTestId('recovery-replace-warning')).toBeNull()
    expect(controls.recovery.hostCovers).toHaveLength(1)

    controls.recovery.coverHostAnswers({
      state: 'covered',
      kit_fingerprint: 'ABCD-EFGH',
      replaced: 'CCCC-DDDD',
      already: false
    })
    await person.click(within(recovery).getByTestId('recovery-replace-host'))
    await person.click(within(recovery).getByTestId('recovery-replace-confirm'))
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-host')).toHaveAttribute('data-state', 'covered')
    })
    expect(controls.recovery.hostCovers).toEqual([{ replace: false }, { replace: true }])
    expect(within(recovery).getByTestId('recovery-host')).toHaveTextContent('ABCD-EFGH')
    expect(within(recovery).getByTestId('recovery-host')).toHaveTextContent('CCCC-DDDD')
    // Covered: the step is done, and no replacement is offered.
    expect(within(recovery).queryByTestId('recovery-cover-host')).toBeNull()
    expect(within(recovery).queryByTestId('recovery-replace-host')).toBeNull()
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-status')).toHaveFocus()
    })
  })

  it('says why a host declined to be set up under this recovery, and that its backups were not changed', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    controls.recovery.coverHostAnswers({
      state: 'left',
      why: { reason: 'declined', cause: { kind: 'no_allowance' } }
    })
    await person.click(await within(recovery).findByTestId('recovery-cover-host'))
    const said = await within(recovery).findByTestId('recovery-host')
    expect(said).toHaveAttribute('data-state', 'left')
    expect(said).toHaveTextContent('no allowance for backup storage')
    expect(said).toHaveTextContent('backups were not changed')
  })

  it('says which service a host stores its backups at, and draws the host name as a technical word', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    controls.recovery.coverHostAnswers({
      state: 'left',
      why: { reason: 'other_service', host: 'sync.example.org' }
    })
    await person.click(await within(recovery).findByTestId('recovery-cover-host'))
    const said = await within(recovery).findByTestId('recovery-host')
    expect(said).toHaveAttribute('data-state', 'left')
    expect(said).toHaveTextContent('Nothing was changed')
    expect(within(said).getByText(technicalWordText('sync.example.org'))).toBeInTheDocument()
  })

  it('draws the kit as a QR code and makes offline copies of the bundle and an archive, each where the dialog put it', async () => {
    const { person, controls, sheet, port } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        {
          archive_id: '0a1b2c3d-0000-4000-8000-000000000001',
          generation: '4',
          published_at_ms: Date.UTC(2026, 9, 12),
          withheld: null,
          held_generation: null,
          checkpoint_generation: null,
          host: null,
          pairing: 'none'
        },
        {
          archive_id: '0a1b2c3d-0000-4000-8000-000000000002',
          generation: null,
          published_at_ms: null,
          withheld: 'nothing',
          held_generation: null,
          checkpoint_generation: null,
          host: null,
          pairing: 'none'
        }
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    const chosen: string[] = []
    port.chooseExportPath = (name) => {
      chosen.push(name)
      return Promise.resolve(`/tmp/${name}`)
    }

    await person.click(within(recovery).getByTestId('recovery-save-qr'))
    await waitFor(() => {
      expect(controls.recovery.qrSaved).toEqual(['/tmp/kalareach-recovery-kit.svg'])
    })

    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    const copies = await within(recovery).findByTestId('recovery-copies')
    expect(within(recovery).getByTestId('recovery-export-help')).toBeInTheDocument()
    expect(copies).toHaveTextContent('generation 4')
    expect(copies).toHaveTextContent('2026-10-12')
    expect(copies).toHaveTextContent('no generation')
    // An archive the service holds nothing of is not offered for copying.
    expect(
      within(recovery).getByTestId('recovery-copy-0a1b2c3d-0000-4000-8000-000000000002')
    ).toBeDisabled()

    await person.click(within(recovery).getByTestId('recovery-copy-0a1b2c3d-0000-4000-8000-000000000001'))
    await waitFor(() => {
      expect(controls.recovery.exportsMade).toEqual([
        {
          path: '/tmp/kalareach-archive-0a1b2c3d.krexport',
          archive: '0a1b2c3d-0000-4000-8000-000000000001'
        }
      ])
    })
    await person.click(within(recovery).getByTestId('recovery-copy-bundle'))
    await waitFor(() => {
      expect(controls.recovery.exportsMade).toHaveLength(2)
    })
    expect(controls.recovery.exportsMade[1]).toEqual({
      path: '/tmp/kalareach-recovery-bundle.krexport',
      archive: null
    })
    expect(chosen).toContain('kalareach-recovery-bundle.krexport')
    await person.click(within(recovery).getByTestId('recovery-copies-close'))
    expect(within(recovery).queryByTestId('recovery-copies')).toBeNull()
  })

  it('tells two generations apart that differ only above 2^53', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        {
          archive_id: '0a1b2c3d-0000-4000-8000-000000000001',
          generation: null,
          published_at_ms: null,
          withheld: 'held_back',
          held_generation: '9007199254740992',
          checkpoint_generation: '9007199254740993',
          host: null,
          pairing: 'none'
        }
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    expect(await within(recovery).findByTestId('recovery-copies')).toHaveTextContent(
      'the service holds generation 9007199254740992, older than generation 9007199254740993 that the recovery bundle verified'
    )
  })

  it('keeps the offline copy of the recovery bundle within reach when the list of archives is refused', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.refuseArchives(
        'the backup checkpoints this device kept when it paired cannot be read (checkpoints.json: not JSON)'
      )
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))

    // The refusal is said, and the copy of the bundle alone is still offered beside it.
    await waitFor(() => {
      expect(sheet).toHaveTextContent('cannot be read (checkpoints.json: not JSON)')
    })
    expect(within(recovery).queryByTestId('recovery-copy-bundle')).toBeInTheDocument()
    await person.click(within(recovery).getByTestId('recovery-copy-bundle'))
    await waitFor(() => {
      expect(controls.recovery.exportsMade).toEqual([
        { path: '/tmp/kalareach-recovery-bundle.krexport', archive: null }
      ])
    })
  })

  it('says why the service holds back an archive when no host is the reason, and offers no copy of it', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        withheldArchive('b1', {
          withheld: 'held_back',
          held_generation: '4',
          checkpoint_generation: '6'
        }),
        withheldArchive('b2', { withheld: 'refused' }),
        withheldArchive('b3', { withheld: 'nothing' }),
        withheldArchive('b4', { withheld: 'bundle_disagree', checkpoint_generation: '8' }),
        offeredArchive('b5', '5', 'none')
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    const copies = await within(recovery).findByTestId('recovery-copies')

    expect(lineOf(recovery, 'b1')).toBe(
      'Archive 0a1b2c3d: the service holds generation 4, older than generation 6 that the recovery bundle verified, so it is not offered.'
    )
    expect(lineOf(recovery, 'b2')).toBe(
      'Archive 0a1b2c3d: what the service holds is not an archive this kit trusts.'
    )
    expect(lineOf(recovery, 'b3')).toBe('Archive 0a1b2c3d: the service holds no generation of it.')
    expect(lineOf(recovery, 'b4')).toBe(
      'Archive 0a1b2c3d: the recovery bundle holds two checkpoints that name different backups for generation 8, so it is not offered.'
    )
    expect(lineOf(recovery, 'b5')).toBe('Archive 0a1b2c3d, generation 5, backed up 2026-10-12.')
    // No host is the reason, so there is no host's way beneath any of them.
    expect(copies.querySelector('.archive-way')).toBeNull()
    // A copy is offered where the bundle permits it and nowhere else.
    for (const suffix of ['b1', 'b2', 'b3', 'b4']) {
      expect(
        within(recovery).getByTestId(`recovery-copy-0a1b2c3d-0000-4000-8000-0000000000${suffix}`),
        `an archive that is not offered has no copy (${suffix})`
      ).toBeDisabled()
    }
    expect(
      within(recovery).getByTestId('recovery-copy-0a1b2c3d-0000-4000-8000-0000000000b5')
    ).toBeEnabled()
  })

  it('says once, above the list, that no host has given a checkpoint yet when every offered archive is owed', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        offeredArchive('c1', '4', 'owed'),
        offeredArchive('c2', '6', 'owed'),
        // A withheld archive is not offered, so it neither holds the note back nor carries it.
        withheldArchive('c3', { withheld: 'nothing', pairing: 'owed' })
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    const copies = await within(recovery).findByTestId('recovery-copies')

    expect(standingAbove(recovery)).toBe(OWED)
    for (const suffix of ['c1', 'c2', 'c3']) {
      expect(standingOf(recovery, suffix), suffix).toBeNull()
    }
    expect(standingNotes(recovery)).toBe(1)
    // The note stands above the list, not inside it, and is as large as the card's other warning.
    expect(copies.contains(within(recovery).getByTestId('recovery-standing'))).toBe(false)
    expect(within(recovery).getByTestId('recovery-standing')).toHaveClass('account-note')
    // The archive's own line is the one it had, and the copy is still offered.
    expect(lineOf(recovery, 'c1')).toBe('Archive 0a1b2c3d, generation 4, backed up 2026-10-12.')
    expect(
      within(recovery).getByTestId('recovery-copy-0a1b2c3d-0000-4000-8000-0000000000c1')
    ).toBeEnabled()
  })

  it('says it under each owed archive, and not above the list, when another offered archive is not owed', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        offeredArchive('c4', '4', 'owed'),
        offeredArchive('c5', '5', 'held'),
        offeredArchive('c6', '6', 'owed')
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')

    expect(standingAbove(recovery)).toBeNull()
    expect(standingOf(recovery, 'c4')).toBe(OWED)
    expect(standingOf(recovery, 'c5')).toBeNull()
    expect(standingOf(recovery, 'c6')).toBe(OWED)
    expect(standingNotes(recovery)).toBe(2)
    expect(within(recovery).getByTestId('recovery-standing-0a1b2c3d-0000-4000-8000-0000000000c4')).toHaveClass(
      'account-note'
    )
  })

  it('says nothing of the hosts under an archive that is held or has no standing, or that is withheld whatever its standing', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        offeredArchive('d1', '4', 'held'),
        offeredArchive('d2', '5', 'none'),
        // A withheld archive has its own words: a host's older backup has no meaning for it.
        withheldArchive('d3', { withheld: 'nothing', pairing: 'owed' }),
        withheldArchive('d4', {
          withheld: 'held_back',
          held_generation: '3',
          checkpoint_generation: '9',
          pairing: 'owed'
        }),
        withheldArchive('d5', { withheld: 'refused', pairing: 'owed' })
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    // Before the list is read there is no archive and so no note.
    expect(standingNotes(recovery)).toBe(0)
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')

    for (const suffix of ['d1', 'd2', 'd3', 'd4', 'd5']) {
      expect(standingOf(recovery, suffix), suffix).toBeNull()
    }
    expect(standingAbove(recovery)).toBeNull()
    expect(standingNotes(recovery)).toBe(0)
    expect(recovery).not.toHaveTextContent('does not yet hold a backup checkpoint')
  })

  it('says, once a copy of an archive is saved, that no host has given a checkpoint yet when its standing is owed', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([offeredArchive('e1', '4', 'owed')])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')

    expect(await savedCopy(person, recovery, 'e1')).toBe(`${COPY_SAVED} ${EXPORT_OWED}`)
    expect(controls.recovery.exportsMade).toEqual([
      {
        path: '/tmp/kalareach-archive-0a1b2c3d.krexport',
        archive: '0a1b2c3d-0000-4000-8000-0000000000e1'
      }
    ])
  })

  it('says only that a copy is saved for an archive that is held or has no standing, and for the bundle alone', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        offeredArchive('f1', '4', 'held'),
        offeredArchive('f2', '5', 'none')
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')

    // The bundle alone is saved with no standing at all: null, which is no reading, is not `none`,
    // which is a reading that found no standing. Neither gives the page anything to say.
    for (const suffix of ['f1', 'f2', 'bundle']) {
      expect(await savedCopy(person, recovery, suffix), suffix).toBe(COPY_SAVED)
    }
    expect(controls.recovery.exportsMade).toHaveLength(3)
    expect(controls.recovery.exportsMade[2]?.archive).toBeNull()
  })

  it('says of a saved copy what the standing was when the copy was made, not what the list said', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([offeredArchive('g1', '4', 'held')])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')
    expect(standingOf(recovery, 'g1')).toBeNull()

    // A host's checkpoint is lost after the list was read: the list is not read again, and the copy
    // is made with the standing it has now.
    act(() => {
      controls.recovery.setArchives([offeredArchive('g1', '4', 'owed')])
    })
    expect(standingOf(recovery, 'g1')).toBeNull()
    expect(await savedCopy(person, recovery, 'g1')).toBe(`${COPY_SAVED} ${EXPORT_OWED}`)

    // A host then gives its checkpoint: the next copy says nothing of it.
    act(() => {
      controls.recovery.setArchives([offeredArchive('g1', '4', 'held')])
    })
    expect(await savedCopy(person, recovery, 'g1')).toBe(COPY_SAVED)
  })

  it('refuses the copy of a listed archive that the recovery bundle no longer names, and says so', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([offeredArchive('k1', '4', 'owed')])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')

    // The bundle changes after the list was read, and the old row is still on the page.
    act(() => {
      controls.recovery.setArchives([])
    })
    const said = await savedCopy(person, recovery, 'k1')
    expect(said).toContain('the recovery bundle names no such archive at this service')
    expect(said).not.toContain(COPY_SAVED)
    expect(controls.recovery.exportsMade).toEqual([])
  })

  it('refuses the copy of an archive that the service has since withheld, and says so', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([offeredArchive('k2', '4', 'held')])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')

    act(() => {
      controls.recovery.setArchives([withheldArchive('k2', { withheld: 'nothing' })])
    })
    const said = await savedCopy(person, recovery, 'k2')
    expect(said).toContain('the service holds no generation of that archive')
    expect(said).not.toContain(COPY_SAVED)
    expect(controls.recovery.exportsMade).toEqual([])
  })

  it('refuses the copy of an archive when the checkpoints cannot be read, and still saves the bundle alone', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([offeredArchive('k3', '4', 'none')])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')

    act(() => {
      controls.recovery.refuseArchives('the backup checkpoints this device kept cannot be read')
    })
    const refused = await savedCopy(person, recovery, 'k3')
    expect(refused).toContain('the backup checkpoints this device kept cannot be read')
    expect(refused).not.toContain(COPY_SAVED)
    expect(controls.recovery.exportsMade).toEqual([])

    // The bundle alone reads no checkpoint, so the refusal does not reach it.
    expect(await savedCopy(person, recovery, 'bundle')).toBe(COPY_SAVED)
    expect(controls.recovery.exportsMade).toEqual([
      { path: '/tmp/kalareach-recovery-bundle.krexport', archive: null }
    ])
  })

  it('names the host whose report keeps an archive back, in each form of the host, with the way that exists beneath it', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives(
        HOST_FORMS.flatMap(({ host }, index) => [
          withheldArchive(`h${index}`, {
            withheld: 'held_back',
            held_generation: '3',
            checkpoint_generation: '9',
            host
          }),
          withheldArchive(`d${index}`, {
            withheld: 'disagree',
            checkpoint_generation: '9',
            host
          }),
          withheldArchive(`s${index}`, {
            withheld: 'host_contradicts',
            checkpoint_generation: '9',
            host
          })
        ])
      )
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    await within(recovery).findByTestId('recovery-copies')

    HOST_FORMS.forEach((form, index) => {
      const states = [
        [`h${index}`, HELD_BACK(form.who, form.look)],
        [`d${index}`, DISAGREE(form.who, form.look)],
        [`s${index}`, ANOTHER_BACKUP(form.who, form.look)]
      ] as const
      for (const [suffix, sentence] of states) {
        expect(lineOf(recovery, suffix), `${form.label}, ${suffix}`).toBe(sentence)
        expect(wayOf(recovery, suffix), `${form.label}, ${suffix}`).toBe(THE_WAY(form.short))
        // A report that holds an archive back is no copy to make: the way beneath it is the command.
        expect(
          within(recovery).getByTestId(`recovery-copy-0a1b2c3d-0000-4000-8000-0000000000${suffix}`)
        ).toBeDisabled()
      }
    })
  })

  it('folds the way beneath an archive under a summary that names it, and holds none where no host is the reason', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        withheldArchive('f1', {
          withheld: 'held_back',
          held_generation: '3',
          checkpoint_generation: '9',
          host: { mark: MARK, name: 'kitchen-pc', listed: true }
        }),
        withheldArchive('f2', {
          withheld: 'held_back',
          held_generation: '3',
          checkpoint_generation: '9'
        })
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    const copies = await within(recovery).findByTestId('recovery-copies')

    // The way is inside a fold that is closed on arrival, and the fold's summary says what the way is for.
    const fold = within(recovery)
      .getByTestId('recovery-way-0a1b2c3d-0000-4000-8000-0000000000f1')
      .closest('details')
    expect(fold).not.toBeNull()
    expect(fold).not.toHaveAttribute('open')
    expect(fold?.querySelector('summary')).toHaveTextContent('Restore on a host computer')
    // The archive that no host holds back has no way and so no fold.
    expect(copies.querySelectorAll('details')).toHaveLength(1)
    expect(
      within(recovery).queryByTestId('recovery-way-0a1b2c3d-0000-4000-8000-0000000000f2')
    ).toBeNull()
  })

  it('shows a host name as the text it is, keeps its mark in groups, and states a generation above 2^53 exactly', async () => {
    const { person, controls, sheet } = await openSheet()
    const hostile = '<b>kitchen</b> & "pc" ‮</li>'
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
      controls.recovery.setArchives([
        withheldArchive('h9', {
          withheld: 'held_back',
          held_generation: '9007199254740993',
          checkpoint_generation: '18446744073709551615',
          host: { mark: MARK, name: hostile, listed: true }
        })
      ])
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await person.click(within(recovery).getByTestId('recovery-export-offline'))
    const copies = await within(recovery).findByTestId('recovery-copies')

    const line = lineOf(recovery, 'h9') ?? ''
    expect(line).toContain(`${hostile} (mark ${MARK}) reported generation 18446744073709551615 of this archive`)
    expect(line).toContain('the service offers generation 9007199254740993, but ')
    expect(line).toContain('so generation 9007199254740993 is not offered.')
    expect(line).toContain(`Look at the backup status on ${hostile} first.`)
    // The name is text: no element came from it, and the list still has its one row.
    expect(copies.querySelector('b')).toBeNull()
    expect(copies.querySelectorAll('li')).toHaveLength(3)
    // The mark stands twice in that line, in four groups each, and reads as the mark on a copy.
    const marks = [...copies.querySelectorAll('.host-mark')]
    expect(marks.map((mark) => mark.textContent)).toEqual([MARK, MARK])
    for (const mark of marks) {
      expect([...mark.querySelectorAll('.host-mark-group')].map((group) => group.textContent)).toEqual([
        '3fa9',
        '1c07',
        'b2e4',
        '77ab'
      ])
    }
  })

  it('holds no word in any sentence of the recovery page that these sentences must not say', () => {
    // Control: the scan finds each word in a sentence that plants it, and skips a host's own name.
    expect(bannedIn('Forget kitchen-pc and pair it again.', ['kitchen-pc'])).not.toEqual([])
    expect(bannedIn('kitchen-pc has lost the backup.', ['kitchen-pc'])).not.toEqual([])
    expect(bannedIn('Two claimants name that backup.', [])).not.toEqual([])
    expect(bannedIn('A second host reports the same backup.', [])).not.toEqual([])
    expect(bannedIn('Look at the backup status on forget-pc first.', ['forget-pc'])).toEqual([])
    expect(bannedIn('Look at the backup status on forget-pc first.', [])).not.toEqual([])

    const names = ['kitchen-pc', 'forget-pc', 'the pc that has lost two claimants', 'a second host']
    const sentences: string[] = []
    for (const name of [...names, null]) {
      for (const listed of [true, false]) {
        const host: RecoveryHost = { mark: MARK, name: listed ? name : null, listed }
        for (const state of ['held_back', 'disagree', 'host_contradicts'] as const) {
          const archive = withheldArchive('x', {
            withheld: state,
            held_generation: '3',
            checkpoint_generation: '9',
            host
          })
          sentences.push(describeArchive(archive), describeRestoreCommand(archive) ?? '')
        }
      }
    }
    for (const withheld of ['held_back', 'refused', 'nothing', 'bundle_disagree'] as const) {
      sentences.push(
        describeArchive(
          withheldArchive('x', { withheld, held_generation: '3', checkpoint_generation: '9' })
        )
      )
    }
    for (const value of Object.values(recoveryWords)) {
      if (typeof value === 'string') sentences.push(value)
    }
    expect(sentences.filter((sentence) => sentence.includes('kr backup restore'))).not.toHaveLength(0)
    for (const sentence of sentences) {
      expect(bannedIn(sentence, names), sentence).toEqual([])
    }
  })

  it('says that a bundle stays where it was made when another sync service is chosen', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    expect(within(recovery).queryByTestId('recovery-stays-at')).toBeNull()

    await person.click(within(sheet).getByTestId('change-sync-service'))
    const input = within(sheet).getByLabelText('Sync service')
    await person.clear(input)
    await person.type(input, 'https://sync.example')
    await person.click(within(sheet).getByTestId('save-sync-service'))
    const stays = await within(recovery).findByTestId('recovery-stays-at')
    expect(stays).toHaveTextContent('reach.kala.to')
    expect(recovery).toHaveAttribute('data-state', 'on')
  })

  it('says when recovery cannot be read, and asks again on request', async () => {
    const { person, controls, sheet } = await openSheet()
    controls.recovery.failReads('this computer’s recovery record could not be read')
    act(() => {
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    expect(await within(recovery).findByTestId('recovery-problem')).toHaveTextContent(
      'recovery record could not be read'
    )
    expect(within(recovery).queryByTestId('recovery-turn-on')).toBeNull()

    controls.recovery.failReads(null)
    await person.click(within(recovery).getByRole('button', { name: 'Try again' }))
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'off')
    })
    expect(within(recovery).queryByTestId('recovery-problem')).toBeNull()
    // The control that was pressed is gone, so focus is on the line that says where things stand.
    await waitFor(() => {
      expect(within(recovery).getByTestId('recovery-status')).toHaveFocus()
    })
  })

  it('does not take focus from a field the person went on to type in', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    const release = controls.recovery.holdTurnOn()
    await person.click(within(recovery).getByTestId('recovery-turn-on'))

    // While the backend is still working, the person opens the other card and types.
    await person.click(within(sheet).getByTestId('change-sync-service'))
    const input = within(sheet).getByLabelText('Sync service')
    await person.clear(input)
    await person.type(input, 'https://sync.exa')
    expect(input).toHaveFocus()

    act(() => {
      release()
    })
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    // The step ended with the person still in the field, and the field kept focus without the
    // person clicking it again.
    await waitFor(() => {
      expect(within(recovery).queryByTestId('recovery-turn-on')).toBeNull()
    })
    expect(input).toHaveFocus()
    expect(within(recovery).getByTestId('recovery-status')).not.toHaveFocus()
    await person.keyboard('mple')
    expect(input).toHaveValue('https://sync.example')
  })

  it('moves focus once its own card has been read again, and not before', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    const status = within(recovery).getByTestId('recovery-status')
    const release = controls.recovery.holdNextRead()

    await person.click(within(recovery).getByTestId('recovery-turn-on'))
    // The turn-on has been answered and the read that follows it has not, so the card still says
    // where things stood and the line a person would land on is not yet the one to land on.
    await waitFor(() => {
      expect(controls.recovery.turnedOn).toBe(1)
    })
    expect(recovery).toHaveAttribute('data-state', 'off')
    expect(status).not.toHaveFocus()

    act(() => {
      release()
    })
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    await waitFor(() => {
      expect(status).toHaveFocus()
    })
  })

  it('ends a change of the service without waiting for recovery to be read', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.account.set(SIGNED_IN)
    })
    await within(sheet).findByTestId('recovery')
    // Another companion's step holds recovery's lock, so recovery's read does not answer.
    const release = controls.recovery.holdNextRead()

    await person.click(within(sheet).getByTestId('change-sync-service'))
    const input = within(sheet).getByLabelText('Sync service')
    await person.clear(input)
    await person.type(input, 'https://sync.example')
    await person.click(within(sheet).getByTestId('save-sync-service'))

    const status = within(sheet).getByTestId('sync-status')
    await waitFor(() => {
      expect(status).toHaveFocus()
    })
    expect(status).toHaveTextContent('sync.example')
    act(() => {
      release()
    })
  })

  it('says a setting that could not be kept in its line, and does not mark the field', async () => {
    const { person, controls, sheet } = await openSheet()
    await within(sheet).findByTestId('sync-service')
    controls.syncService.failKeeping('The sync service setting could not be kept.')

    await person.click(within(sheet).getByTestId('change-sync-service'))
    const input = within(sheet).getByLabelText('Sync service')
    await person.clear(input)
    await person.type(input, 'https://sync.example')
    await person.click(within(sheet).getByTestId('save-sync-service'))

    // The value is a good one and the disk is not, so there is nothing in the field to mend.
    const status = within(sheet).getByTestId('sync-status')
    await waitFor(() => {
      expect(status).toHaveFocus()
    })
    expect(status).toHaveTextContent('could not be kept')
    expect(input).not.toHaveAttribute('aria-invalid')
    expect(within(sheet).getByTestId('sync-service')).toHaveTextContent('reach.kala.to')
  })

  it('does not pull focus back into a refused field once the person has gone elsewhere', async () => {
    const { person, controls, sheet } = await openSheet()
    act(() => {
      controls.account.set(SIGNED_IN)
    })
    await within(sheet).findByTestId('recovery')

    await person.click(within(sheet).getByTestId('change-sync-service'))
    const input = within(sheet).getByLabelText('Sync service')
    await person.clear(input)
    await person.type(input, 'http://sync.example')
    const release = controls.syncService.holdNextRead()
    await person.click(within(sheet).getByTestId('save-sync-service'))

    // While the card is read again, the person moves on to a control of the account card.
    const signOut = within(sheet).getByRole('button', { name: 'Sign out' })
    act(() => {
      signOut.focus()
    })
    act(() => {
      release()
    })
    await waitFor(() => {
      expect(within(sheet).getByTestId('save-sync-service')).toBeEnabled()
    })
    expect(signOut).toHaveFocus()
    expect(input).not.toHaveFocus()
  })

  it('names nothing to buy in any state', async () => {
    const { controls, sheet } = await openSheet()
    for (const state of ['off', 'unfinished', 'on', 'unsettled'] as const) {
      act(() => {
        controls.recovery.set({ state, kept_at: state === 'off' ? null : 'reach.kala.to' })
        controls.account.set({ ...SIGNED_IN, generation: state })
      })
      const recovery = await within(sheet).findByTestId('recovery')
      await waitFor(() => {
        expect(recovery).toHaveAttribute('data-state', state)
      })
      const text = (sheet.textContent ?? '').toLowerCase()
      for (const word of PURCHASE_WORDS) {
        expect(text, `${state}: ${word}`).not.toContain(word)
      }
    }
  })
})

describe('the settings saved with the recovery bundle', () => {
  const ON = { state: 'on', kept_at: 'reach.kala.to' } as const

  async function openOn(settings?: RecoveryView['settings']) {
    const opened = await openSheet()
    act(() => {
      opened.controls.recovery.set(settings === undefined ? ON : { ...ON, settings })
      opened.controls.account.set(SIGNED_IN)
    })
    const recovery = await within(opened.sheet).findByTestId('recovery')
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    return { ...opened, recovery }
  }

  it.each([
    [{ state: 'saved' }, 'Settings are saved with your recovery bundle.'],
    [
      { state: 'not_saved', why: 'service' },
      'Settings are not saved yet: the sync service could not be reached.'
    ],
    [
      { state: 'not_saved', why: 'moved' },
      'Settings are not saved yet: your recovery bundle changed during the save, so KalaReach will try again.'
    ],
    [
      { state: 'not_saved', why: 'settings_file' },
      "Settings are not saved yet: this device's settings file cannot be read."
    ],
    [
      { state: 'not_saved', why: 'seed' },
      "Settings are not saved yet: this device's recovery seed could not be read."
    ],
    [
      { state: 'not_saved', why: 'bundle' },
      "Settings are not saved yet: the recovery bundle at the service does not open with this device's seed."
    ],
    [
      { state: 'not_saved', why: 'records' },
      "Settings are not saved yet: this device's recovery records could not be read."
    ],
    [{ state: 'not_saved', why: 'no_room' }, 'Your recovery bundle has no room for your settings.'],
    [{ state: 'stopped' }, 'Saving settings with your recovery bundle is off.']
  ] as const)('says where they stand: %j', async (line, words) => {
    const { recovery } = await openOn(line)
    expect(await within(recovery).findByTestId('recovery-settings')).toHaveTextContent(words)
    expect(within(recovery).getByTestId('recovery-settings')).toHaveAttribute(
      'data-state',
      line.state
    )
  })

  it('shows a failed save and then a saved one as a step ends by itself, with no action of the person', async () => {
    const { controls, recovery } = await openOn({ state: 'saved' })
    const line = () => within(recovery).getByTestId('recovery-settings')
    expect(await within(recovery).findByTestId('recovery-settings')).toHaveAttribute(
      'data-state',
      'saved'
    )
    act(() => {
      controls.recovery.changeByItself({ settings: { state: 'not_saved', why: 'service' } })
    })
    await waitFor(() => {
      expect(line()).toHaveAttribute('data-state', 'not_saved')
    })
    expect(line()).toHaveTextContent('the sync service could not be reached')
    act(() => {
      controls.recovery.changeByItself({ settings: { state: 'saved' } })
    })
    await waitFor(() => {
      expect(line()).toHaveAttribute('data-state', 'saved')
    })
    // A change that the bundle does not hold yet takes the line away.
    act(() => {
      controls.recovery.changeByItself({ settings: undefined })
    })
    await waitFor(() => {
      expect(within(recovery).queryByTestId('recovery-settings')).toBeNull()
    })
  })

  it('says nothing while no step has ended or this release does not save them', async () => {
    const { recovery } = await openOn()
    expect(within(recovery).queryByTestId('recovery-settings')).toBeNull()
    expect(within(recovery).queryByTestId('recovery-resume-settings')).toBeNull()
  })

  it('offers "Save them again" only where saving is off', async () => {
    const { recovery } = await openOn({ state: 'saved' })
    expect(within(recovery).queryByRole('button', { name: 'Save them again' })).toBeNull()
  })

  it('turns saving back on from the stopped line', async () => {
    const { person, controls, recovery } = await openOn({ state: 'stopped' })
    await person.click(within(recovery).getByRole('button', { name: 'Save them again' }))
    await waitFor(() => {
      expect(controls.recovery.settingsResumed).toBe(1)
    })
    await waitFor(() => {
      expect(within(recovery).queryByTestId('recovery-settings')).toBeNull()
    })
    expect(within(recovery).queryByRole('button', { name: 'Save them again' })).toBeNull()
  })
})

describe('restoring the settings with the kit', () => {
  async function openOff() {
    const opened = await openSheet()
    act(() => {
      opened.controls.account.set(SIGNED_IN)
    })
    const restore = await within(opened.sheet).findByTestId('recovery-restore')
    return { ...opened, restore }
  }

  it('is offered where recovery is off, in the approved words, and not where it is on', async () => {
    const { restore, sheet } = await openOff()
    expect(within(sheet).getByText('Restore your settings')).toBeInTheDocument()
    expect(restore).toHaveTextContent(
      'Choose the recovery kit you saved. KalaReach opens your recovery bundle with it and puts ' +
        'your settings back on this device. It does not bring back your hosts or your pairings: ' +
        'pair this device with a host again.'
    )
    expect(within(restore).getByLabelText('From my account')).toBeChecked()
    expect(within(restore).getByLabelText('From an exported bundle file')).not.toBeChecked()
    expect(within(restore).getByRole('button', { name: 'Choose kit and restore' })).toBeEnabled()
  })

  it('is not offered where recovery is on', async () => {
    const { sheet, controls } = await openSheet()
    act(() => {
      controls.recovery.set({ state: 'on', kept_at: 'reach.kala.to' })
      controls.account.set(SIGNED_IN)
    })
    const recovery = await within(sheet).findByTestId('recovery')
    await waitFor(() => {
      expect(recovery).toHaveAttribute('data-state', 'on')
    })
    expect(within(sheet).queryByTestId('recovery-restore')).toBeNull()
    expect(within(sheet).queryByText('Restore your settings')).toBeNull()
  })

  it('asks for the account or the file by the person’s choice, and names no path', async () => {
    const { person, controls, restore } = await openOff()
    controls.recovery.restoreAnswers({ state: 'cancelled' })
    await person.click(within(restore).getByRole('button', { name: 'Choose kit and restore' }))
    await waitFor(() => {
      expect(controls.recovery.restoresAsked).toEqual([{ fromFile: false }])
    })
    await person.click(within(restore).getByLabelText('From an exported bundle file'))
    await person.click(within(restore).getByRole('button', { name: 'Choose kit and restore' }))
    await waitFor(() => {
      expect(controls.recovery.restoresAsked).toEqual([{ fromFile: false }, { fromFile: true }])
    })
    // A panel the person closed shows nothing.
    expect(within(restore).queryByTestId('recovery-restore-said')).toBeNull()
  })

  it.each([
    [
      { state: 'restored', bundle_written_at_ms: Date.UTC(2026, 10, 20, 9) },
      'Your settings are back on this device. Your recovery bundle was last written on ' +
        `${new Date(Date.UTC(2026, 10, 20, 9)).toLocaleDateString()}; ` +
        'changes you made after that are not in it. To sync them, pair this device with your host ' +
        'again and confirm the pairing as the owner. Then join the settings that another of your ' +
        'devices shares, or start syncing them from this device.'
    ],
    [
      { state: 'already_chosen' },
      'This device already has settings of its own, so nothing was replaced. Restore on a device ' +
        'you have not set up, or change the settings yourself.'
    ],
    [
      { state: 'file_unreadable' },
      "This device's settings file cannot be read, so nothing was changed."
    ],
    [
      { state: 'none_saved' },
      'Your recovery bundle holds no saved settings, so nothing was changed on this device.'
    ],
    [
      { state: 'unusable' },
      'The settings saved with your recovery bundle cannot be used on this device, so nothing was changed.'
    ],
    [
      { state: 'needs_newer' },
      'Your recovery bundle opened, but this version of KalaReach cannot read it. A later version ' +
        'may have written it. Update KalaReach, then try again.'
    ]
  ] as const)('says what it came to: %j', async (answer, words) => {
    const { person, controls, restore } = await openOff()
    controls.recovery.restoreAnswers(answer)
    await person.click(within(restore).getByRole('button', { name: 'Choose kit and restore' }))
    expect(await within(restore).findByTestId('recovery-restore-said')).toHaveTextContent(words)
  })
})

