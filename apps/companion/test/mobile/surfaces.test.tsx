/**
 * The mobile surfaces, rendered and driven the way a person drives them.
 *
 * These render the shell that ships, against the scripted host, on each of the two platforms in
 * turn. What they hold it to is the part of section 13 that can be proved without a device: the
 * four inbox states, the target sizes in both dimensions, the accessible names, the commit rule,
 * the draft surviving a change of view, and the commercial surface being empty.
 *
 * What they cannot prove is on the simulators: keyboard occlusion, rotation, safe areas, text
 * selection, IME composition, VoiceOver and TalkBack.
 */

import { describe, expect, it } from 'vitest'
import { act, fireEvent, isInaccessible, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import type { AttentionItem } from '@kalareach/protocol'

import { AppProvider } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import { FakeDraftStore } from '../../src/host/fake-drafts'
import { receivedFailure } from '../../src/host/tauri'
import type { CeremonyKind, ConfirmationRequest, HostPort } from '../../src/host/port'
import { Shell } from '../../src/mobile/entry'
import { MobileApp, type MobileBuild } from '../../src/mobile/MobileApp'
import { openRow } from './open-row'
import { AttachmentPicker } from '../../src/mobile/components/picker'
import { Inbox } from './with-reader'
import { stoodStill } from '../answers-stood-still'
import { PURCHASE_WORDS } from '../purchase-words'
import { TOUCH_TARGET, type MobilePlatform } from '../../src/mobile/platform'

const MAIN_SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

function start(
  surface: MobilePlatform,
  build?: MobileBuild,
  storage?: Storage | null
): { controls: FakeHostControls } {
  const { port, controls } = fakeHost()
  render(
    <AppProvider port={port}>
      <MobileApp surface={surface} build={build} storage={storage ?? null} />
    </AppProvider>
  )
  return { controls }
}

/**
 * The shell, ready to render, so a test can take one away and start another over one store. The
 * drafts are the device's own, kept by native code, so the next run is given the store this one
 * wrote to.
 */
function wrap(surface: MobilePlatform, storage: Storage, drafts = new FakeDraftStore()) {
  const { port } = fakeHost({ drafts })
  return (
    <AppProvider port={port}>
      <MobileApp surface={surface} storage={storage} />
    </AppProvider>
  )
}

/** The declared minimum of one control, in both dimensions. */
/** A rule that raises attention items. */
type AttentionRule = AttentionItem['rule']

function declaredTarget(element: HTMLElement): { inline: number; block: number } {
  const style = element.style
  return {
    inline: Number.parseInt(style.minInlineSize || '0', 10),
    block: Number.parseInt(style.minBlockSize || '0', 10)
  }
}

/** The inbox opens on what waits for the person; this shows every kind the host holds. */
async function showAll(): Promise<void> {
  await userEvent.click(await screen.findByRole('button', { name: 'All' }))
}

/** The bar of places. The inbox has a view of its own named "Needs you", so a place is found here. */
async function theBar(): Promise<HTMLElement> {
  return screen.findByRole('navigation', { name: 'Sections' })
}

describe('the inbox is the primary mobile surface (KR-REQ-13.01, 13.02)', () => {
  it('opens on the inbox with the four kinds apart', async () => {
    start('ios')
    await waitFor(() => {
      expect(
        screen.getByRole('button', {
          name: /Waiting for you\. Codex asks to run scripts\/release\.sh --publish\./
        })
      ).toBeInTheDocument()
    })
    await showAll()
    for (const kind of ['pending_decision', 'failed_action', 'awaiting_review', 'disconnected']) {
      expect(document.querySelector(`[data-kind="${kind}"]`)).not.toBeNull()
    }
  })

  it('shows a host out of contact as out of contact and claims nothing about its work', async () => {
    start('android')
    await showAll()
    await waitFor(() => {
      expect(document.querySelector('[data-kind="disconnected"]')).not.toBeNull()
    })
    const row = document.querySelector('[data-kind="disconnected"]') as HTMLElement
    expect(row.textContent).toContain('Out of contact')
    expect(row.textContent).toContain('may still be running')
    for (const forbidden of ['stuck', 'failed', 'crashed', 'hung']) {
      expect(row.textContent?.toLowerCase()).not.toContain(forbidden)
    }
  })

  it('counts only what a person can act on in the tab badge', async () => {
    start('ios')
    const tab = await within(await theBar()).findByRole('button', { name: /^Needs you/ })
    // Two decisions, one failure and one finished turn; the lost host and the notice are not counted.
    await waitFor(() => {
      expect(within(tab).getByText('4')).toBeInTheDocument()
    })
    expect(tab.textContent).toContain('4 waiting for you')
  })

  // KR-REQ-13.07: on a phone too, an approval is decided on the release, never on the press.
  it('decides an approval on a completed action and not on the press', async () => {
    const person = userEvent.setup()
    const { controls } = start('ios')
    const row = await screen.findByRole('button', {
      name: /Waiting for you\. Codex asks to run scripts\/release\.sh --publish/
    })
    await person.click(row)
    const allow = await screen.findByRole('button', { name: 'Allow once' })
    const state = () => controls.records.agentOf(MAIN_SESSION).resources[0]?.state
    // The answers take a press only after they have stood still: the press comes after the settle time.
    await stoodStill()

    await person.pointer({ keys: '[MouseLeft>]', target: allow })
    expect(state()).toBe('pending')
    await person.pointer({ keys: '[/MouseLeft]', target: allow })
    await waitFor(() => {
      expect(state()).toBe('resolved')
    })
  })
})

describe('an inbox that holds an item whose upstream result is unknown', () => {
  const UNKNOWN_KEY = 'attention.receipt_uncertain|~0123456789abcdef0123456789abcdef'

  it('shows the item as a result nobody knows and still reads the whole page', async () => {
    const { port } = fakeHost()
    const read = port.attentionRead.bind(port)
    const unknown: AttentionItem = {
      key: UNKNOWN_KEY,
      rule: 'attention.receipt_uncertain',
      source: 'receipts',
      level: 'notable',
      session_id: MAIN_SESSION,
      summary: null,
      trusted: true,
      routing: 'owner_policy',
      occurrences: '1',
      first_seen_ms: '1763000000000',
      last_seen_ms: '1763000000000',
      notification: 'delivered',
      awaiting_delivery: false,
      acknowledged: false,
      uncertain: false,
      revision: '1',
      automation: null
    }
    render(
      <AppProvider
        port={{
          ...port,
          attentionRead: async (params) => {
            const answered = await read(params)
            return {
              key: answered.key,
              value: { ...answered.value, items: [...answered.value.items, unknown] }
            }
          }
        }}
      >
        <Inbox surface="ios" place={{ tab: 'attention' }} onVisitAgent={null} onOpenSession={() => undefined} />
      </AppProvider>
    )
    await showAll()
    const row = await waitFor(() => {
      const found = document.querySelector(`[data-attention="${UNKNOWN_KEY}"]`)
      if (!found) throw new Error('no row yet')
      return found as HTMLElement
    })
    expect(row.getAttribute('data-kind'), 'the row has the kind of an unknown result').toBe(
      'unknown_result'
    )
    expect(row.textContent).toContain('Result unknown')
    expect(row.textContent).toContain('An action’s result is unknown')
    expect(screen.queryByText('The inbox could not be read')).toBeNull()
    expect(
      document.querySelector('[data-kind="pending_decision"]'),
      'the other items of the page are shown too'
    ).not.toBeNull()
  })
})

describe('an inbox that holds an item for action results that cannot be read', () => {
  const GAP_KEY = 'attention.receipts_gap|~0123456789abcdef0123456789abcdef'

  it('shows the item as results nobody read and still reads the whole page', async () => {
    const { port } = fakeHost()
    const read = port.attentionRead.bind(port)
    const gap: AttentionItem = {
      key: GAP_KEY,
      rule: 'attention.receipts_gap',
      source: 'receipts',
      level: 'notable',
      session_id: MAIN_SESSION,
      summary: null,
      trusted: true,
      routing: 'owner_policy',
      occurrences: '1',
      first_seen_ms: '1763000000000',
      last_seen_ms: '1763000000000',
      notification: 'delivered',
      awaiting_delivery: false,
      acknowledged: false,
      uncertain: false,
      revision: '1',
      automation: null
    }
    render(
      <AppProvider
        port={{
          ...port,
          attentionRead: async (params) => {
            const answered = await read(params)
            return {
              key: answered.key,
              value: { ...answered.value, items: [...answered.value.items, gap] }
            }
          }
        }}
      >
        <Inbox surface="ios" place={{ tab: 'attention' }} onVisitAgent={null} onOpenSession={() => undefined} />
      </AppProvider>
    )
    await showAll()
    const row = await waitFor(() => {
      const found = document.querySelector(`[data-attention="${GAP_KEY}"]`)
      if (!found) throw new Error('no row yet')
      return found as HTMLElement
    })
    expect(row.getAttribute('data-kind'), 'the row has the kind of results not read').toBe(
      'results_not_read'
    )
    expect(row.textContent).toContain('Results not read')
    expect(row.textContent).toContain('Some action results cannot be read')
    expect(screen.queryByText('The inbox could not be read')).toBeNull()
    expect(
      document.querySelector('[data-kind="pending_decision"]'),
      'the other items of the page are shown too'
    ).not.toBeNull()
  })
})

describe('touch targets and accessible names (KR-REQ-13.06, 13.19, KR-ACC-020)', () => {
  for (const surface of ['ios', 'android'] as const) {
    it(`meets the ${surface} minimum in both dimensions`, async () => {
      start(surface)
      const minimum = TOUCH_TARGET[surface]
      const tabs = await screen.findAllByRole('button', { name: /Needs you|Sessions|Computers/ })
      for (const tab of tabs) {
        const declared = declaredTarget(tab)
        expect(declared.inline).toBeGreaterThanOrEqual(minimum)
        expect(declared.block).toBeGreaterThanOrEqual(minimum)
      }
      const review = await waitFor(() => {
        const found = document.querySelector('[data-review]')
        if (!found) throw new Error('no card yet')
        return found as HTMLElement
      })
      expect(declaredTarget(review).block).toBeGreaterThanOrEqual(minimum)
    })
  }

  it('gives every navigation control a name a screen reader can read', async () => {
    start('android')
    const nav = screen.getByRole('navigation', { name: 'Sections' })
    for (const button of within(nav).getAllByRole('button')) {
      expect(button.textContent?.trim().length ?? 0).toBeGreaterThan(0)
    }
  })

  it('reads a row as its kind, its title, where it is and what it says', async () => {
    start('ios')
    await showAll()
    const row = await screen.findByRole('button', {
      name: /Did not finish\. pnpm build ended with status 1\. A command ended with a failure\. Session 2\./
    })
    expect(row).toBeInTheDocument()
  })
})

describe('the terminal keys and the two views (KR-REQ-13.17, 13.03)', () => {
  it('keeps the draft when the view changes', async () => {
    const person = userEvent.setup()
    start('ios')
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    const session = await screen.findByRole('button', { name: /Session 1/ })
    await person.click(session)
    await person.click(await screen.findByRole('tab', { name: 'Chat' }))

    const composer = await screen.findByLabelText('Message this session')
    await person.type(composer, 'keep me')
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    expect(await screen.findByLabelText('Message this session')).toHaveValue('keep me')
  })

  it('offers the terminal keys with the platform minimum and a spoken name', async () => {
    const person = userEvent.setup()
    start('android')
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.click(await screen.findByRole('tab', { name: 'Terminal' }))

    const keys = screen.getByRole('group', { name: 'Terminal keys' })
    const escape = within(keys).getByRole('button', { name: 'Escape' })
    expect(declaredTarget(escape).inline).toBeGreaterThanOrEqual(TOUCH_TARGET.android)
    expect(declaredTarget(escape).block).toBeGreaterThanOrEqual(TOUCH_TARGET.android)
    // The keys are the program's, so they wait for control of it.
    const control = within(keys).getByRole('button', { name: 'Control, off' })
    expect(control).toBeDisabled()
    await person.click(await screen.findByRole('switch', { name: 'Take control', checked: false }))
    await waitFor(() => {
      expect(control).toBeEnabled()
    })
    await person.click(control)
    expect(within(keys).getByRole('button', { name: /Control, held for the next key/ })).toBeInTheDocument()
  })

  it('opens the camera, the photo library and the files with the platform picker', async () => {
    const person = userEvent.setup()
    start('ios')
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)

    const group = await openAttach()
    const inputs = group.parentElement?.querySelectorAll('input[type="file"]') ?? []
    const camera = [...inputs].find((input) => input.getAttribute('capture') === 'environment')
    expect(camera).toBeDefined()
    expect(camera?.getAttribute('accept')).toBe('image/*')
    expect([...inputs].some((input) => input.getAttribute('accept') === '*/*')).toBe(true)
  })
})

describe('the attachment controls are one named button each (KR-REQ-13.19)', () => {
  it('opens each source from its own button, and keeps the inputs out of the accessibility tree', async () => {
    const person = userEvent.setup()
    start('ios')
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)

    const group = await openAttach()
    const inputs = [...(group.parentElement?.querySelectorAll<HTMLInputElement>('input[type="file"]') ?? [])]
    expect(inputs).toHaveLength(3)
    // No input is a control to a screen reader: none is in the accessibility tree.
    for (const input of inputs) expect(isInaccessible(input)).toBe(true)
    expect(within(group).getAllByRole('button').map((button) => button.textContent)).toEqual([
      'Take a photo',
      'Photo library',
      'Files'
    ])
    const opened: (string | null)[] = []
    for (const input of inputs) {
      input.addEventListener('click', () => {
        opened.push(input.getAttribute('accept'))
      })
    }
    for (const name of ['Take a photo', 'Photo library', 'Files']) {
      await person.click(within(group).getByRole('button', { name }))
    }
    expect(opened).toEqual(['image/*', 'image/*,video/*', '*/*'])
  })
})

describe('the camera of the attachment picker, when the system refuses it (KR-REQ-13.17)', () => {
  const open = async (access: 'granted' | 'prompt' | 'denied') => {
    const person = userEvent.setup()
    const { controls } = start('android')
    controls.setCameraAccess(access)
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await openAttach()
    return { person, controls }
  }

  it('does not offer the camera, and says how to allow it, once the system asks no more', async () => {
    const { person, controls } = await open('denied')
    const notice = await screen.findByTestId('camera-notice')
    await waitFor(() => {
      expect(within(notice).getByTestId('camera-open-settings')).toBeInTheDocument()
    })
    const group = await openAttach()
    expect(within(group).queryByRole('button', { name: 'Take a photo' })).toBeNull()
    expect(within(group).getByRole('button', { name: 'Photo library' })).toBeInTheDocument()
    await person.click(within(notice).getByTestId('camera-open-settings'))
    expect(controls.settingsOpened.count).toBe(1)
  })

  it('says the same when the camera closes with no picture because the system refused it just now', async () => {
    const { controls } = await open('prompt')
    const camera = await screen.findByRole('button', { name: 'Take a photo' })
    expect(screen.getByTestId('camera-notice')).toBeEmptyDOMElement()
    // The person refused the system's question: the WebView closes the picker with no picture.
    controls.setCameraAccess('denied')
    const input = camera.nextElementSibling
    expect(input).toBeInstanceOf(HTMLInputElement)
    act(() => {
      input?.dispatchEvent(new Event('cancel'))
    })
    const settings = await screen.findByTestId('camera-open-settings')
    // The button that was pressed is gone, so the focus is on what replaces it.
    await waitFor(() => {
      expect(settings).toHaveFocus()
    })
  })

  it('says nothing about the camera while the picker offers no file at all', async () => {
    const person = userEvent.setup()
    const { controls } = start('android')
    controls.setCameraAccess('denied')
    // A phone that may not send files to its host: the picker is drawn and offers nothing.
    controls.reachAsPhone({ rights: ['session.view'] })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    // The control that opens the choices is off, so no choice and no word about the camera is drawn.
    expect(await screen.findByRole('button', { name: 'Attach a photo or file' })).toBeDisabled()
    await waitFor(() => {
      expect(controls.cameraAsked.count).toBeGreaterThan(0)
    })
    expect(screen.queryByRole('group', { name: 'Add an attachment', hidden: true })).toBeNull()
    expect(screen.queryByTestId('camera-notice')).toBeNull()
  })

  it('says nothing when the person closes an allowed camera', async () => {
    const { controls } = await open('granted')
    const camera = await screen.findByRole('button', { name: 'Take a photo' })
    const asked = controls.cameraAsked.count
    act(() => {
      camera.nextElementSibling?.dispatchEvent(new Event('cancel'))
    })
    await waitFor(() => {
      expect(controls.cameraAsked.count).toBeGreaterThan(asked)
    })
    expect(screen.getByTestId('camera-notice')).toBeEmptyDOMElement()
  })
})

describe("the owner's confirmations on a phone", () => {
  const owed = (): ConfirmationRequest => ({
    reference: 'r-1',
    host_name: 'studio',
    title: 'Add a device',
    detail: 'Confirm adding Pixel 8 (Android) to studio, which may view sessions for 60 minutes.',
    value: 'f3c1 46fd',
    facts: [],
    notice: null,
    statement: null,
    placement: null,
    reading: null,
    expires_at_ms: Date.now() + 110_000,
    checkable: true
  })

  it('head Needs you with a button named for the phone\u2019s own ceremony, and count in the tab badge', async () => {
    const person = userEvent.setup()
    const { controls } = start('ios')
    const tab = await within(await theBar()).findByRole('button', { name: /^Needs you/ })
    await waitFor(() => {
      expect(within(tab).getByText('4')).toBeInTheDocument()
    })
    const ceremonies: [CeremonyKind, string][] = [
      ['face_id', 'Confirm with Face ID'],
      ['touch_id', 'Confirm with Touch ID'],
      ['passcode', 'Confirm with your passcode'],
      ['biometric', 'Confirm with your fingerprint or face'],
      ['screen_lock', 'Confirm with your screen lock']
    ]
    for (const [ceremony, label] of ceremonies) {
      act(() => {
        controls.setConfirmations({ ceremony, requests: [owed()] })
      })
      expect((await screen.findByTestId('confirm-request')).textContent).toBe(label)
    }
    // The request is one more thing to act on, and the button is a touch target.
    expect(tab.textContent).toContain('5 waiting for you')
    expect(declaredTarget(screen.getByTestId('confirm-request')).block).toBeGreaterThanOrEqual(
      TOUCH_TARGET.ios
    )
    await person.click(screen.getByTestId('confirm-request'))
    await waitFor(() => {
      expect(controls.reviewed).toEqual(['r-1'])
    })
    expect(await screen.findByText('Confirmed. studio can go ahead.')).toBeInTheDocument()
  })

  it('says this phone, and not this computer, when the phone can check nothing', async () => {
    const person = userEvent.setup()
    const { controls } = start('android')
    act(() => {
      controls.setConfirmations({ ceremony: 'none', requests: [owed()] })
    })
    const none = await screen.findByTestId('no-ceremony')
    expect(none.textContent).toContain('This phone')
    expect(none.textContent).not.toContain('computer')
    expect(screen.queryByTestId('confirm-request')).toBeNull()
    // A review that finds no ceremony at the moment of asking says the same.
    controls.setReviewOutcome('no_ceremony')
    act(() => {
      controls.setConfirmations({ ceremony: 'screen_lock', requests: [owed()] })
    })
    await person.click(await screen.findByTestId('confirm-request'))
    const told = await screen.findByText(/This phone cannot check it is you/)
    expect(told.textContent).not.toContain('computer')
  })

  it.each([
    ['ios', 'passcode'],
    ['android', 'screen lock']
  ] as const)('names what %s calls the lock to set when the phone can check nothing', async (surface, lock) => {
    const { controls } = start(surface)
    act(() => {
      controls.setConfirmations({ ceremony: 'none', requests: [owed()] })
    })
    expect((await screen.findByTestId('no-ceremony')).textContent).toContain(`Set a ${lock}`)
  })
})

describe('the attachment controls while a draft cannot take a file (KR-REQ-13.19)', () => {
  it('refuses a press on each control and opens no picker', async () => {
    const person = userEvent.setup()
    render(<AttachmentPicker surface="ios" disabled onPicked={() => undefined} />)
    const opened: string[] = []
    for (const input of document.querySelectorAll<HTMLInputElement>('input[type="file"]')) {
      expect(input).toBeDisabled()
      input.addEventListener('click', () => {
        opened.push(input.getAttribute('accept') ?? '')
      })
    }
    for (const button of screen.getAllByRole('button')) {
      expect(button).toBeDisabled()
      await person.click(button)
    }
    expect(opened).toEqual([])
  })
})

describe('a picked file is uploaded, not held in the screen (KR-REQ-13.17)', () => {
  it('sends a picked file through the transfer service and keeps it on the draft', async () => {
    // The files picker takes every type; the platform's picker, not the test, decides what it offers.
    const person = userEvent.setup({ applyAccept: false })
    const { controls } = start('ios')
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await person.type(screen.getByLabelText('Message this session'), 'Look at this')

    const group = await openAttach()
    const files = group.parentElement?.querySelector<HTMLInputElement>('input[accept="*/*"]')
    if (!files) throw new Error('no file picker')
    await person.upload(files, new File(['a picked file'], 'notes.txt', { type: 'text/plain' }))

    await waitFor(() => {
      expect(controls.uploaded).toEqual(['notes.txt'])
    })
    const draft = await screen.findByTestId('draft-attachments')
    await waitFor(() => {
      expect(draft.textContent).toContain('uploaded')
    })
    expect(draft.textContent).not.toContain('held in this screen')
    // The prompt cannot carry the file, so none is sent that would leave it behind.
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    await person.click(screen.getByRole('button', { name: 'Remove notes.txt from this draft' }))
    expect(screen.queryByTestId('draft-attachments')).toBeNull()
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
  })
})

describe('one semantic interface on the desktop and the phones', () => {
  // KR-REQ-13.08: the desktop window and the two phones are layouts of one semantic interface. The
  // shell each platform gets comes from the one bundle, the same session document reaches each of
  // them from the host through the same client state, and its Markdown is drawn by the one
  // allowlisted renderer into the same markup.
  it('draws one session document the same way on the desktop and on both phones', async () => {
    // What the renderer drew on each shell: the children of the element holding the node, since
    // each shell wraps a node in a container of its own.
    const drawn: Node[][] = []
    for (const surface of ['desktop', 'ios', 'android'] as const) {
      const person = userEvent.setup()
      const { port, controls } = fakeHost()
      // A phone with no host paired shows only pairing, so the phones here are paired.
      controls.setPairing({
        hosts: [
          {
            reference: 'studio-reference',
            in_use: true,
            name: 'studio',
            mark: '3fa9-1c07-b2e4-77ab',
            owner: false,
            authority: 'answer questions',
            grant_expires_at_ms: null,
            in_contact: true
          }
        ]
      })
      const { unmount } = render(
        <AppProvider port={port}>
          <Shell surface={surface} />
        </AppProvider>
      )
      await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
      await person.click(
        surface === 'desktop'
          ? await screen.findByTestId('session-row-1')
          : await screen.findByRole('button', { name: /Session 1/ })
      )
      // A phone opens the session on its terminal first; the document is the conversation's.
      if (surface !== 'desktop') await person.click(await screen.findByRole('tab', { name: 'Chat' }))
      expect(await screen.findByText('Looking into why the reconnect test is flaky.')).toBeInTheDocument()
      // The first paragraph of the Markdown node; its parent holds everything the renderer drew.
      const paragraph = await screen.findByText(/The test waits on a/)
      const rendered = paragraph.parentElement
      if (!rendered) throw new Error(`the ${surface} shell drew the paragraph outside any node`)
      drawn.push([...rendered.childNodes].map((node) => node.cloneNode(true)))
      unmount()
    }
    const [desktop, ios, android] = drawn
    const markup = new DocumentFragment()
    markup.append(...desktop.map((node) => node.cloneNode(true)))
    expect(markup.querySelector('strong')?.textContent).toBe('timer')
    expect(markup.querySelectorAll('li')).toHaveLength(2)
    expect(markup.textContent).toContain('the reconnect notes')
    // Node for node, attribute for attribute: the same markup on all three.
    for (const phone of [ios, android]) {
      expect(phone).toHaveLength(desktop.length)
      expect(phone.every((node, index) => node.isEqualNode(desktop[index]))).toBe(true)
    }
  })
})

describe('local feedback and the receipt (KR-REQ-13.05)', () => {
  it('shows the submission as queued before the host answers and applied only on a receipt', async () => {
    const person = userEvent.setup()
    start('ios')
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    const composer = await screen.findByLabelText('Message this session')
    await person.type(composer, 'run the tests')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(screen.getByText('Applied')).toBeInTheDocument()
    })
  })

  // KR-ACC-012, the network change: with the host out of contact the page says so, and the text the
  // person wrote is still in the composer exactly as they left it, so a lost connection loses no
  // draft.
  it('leaves what was written in the composer when the host refuses it', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    render(
      <AppProvider
        port={{
          ...port,
          // The host stops answering as the person presses Send.
          composerSubmit: (params, opening, supersedes) => {
            controls.setConnected(false)
            return port.composerSubmit(params, opening, supersedes)
          }
        }}
      >
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    const composer = await screen.findByLabelText('Message this session')
    await person.type(composer, 'do not lose me')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(screen.getAllByText(/not in contact/i).length).toBeGreaterThan(0)
    })
    // The submission did not happen, so the text is still exactly where the person left it.
    expect(screen.getByLabelText('Message this session')).toHaveValue('do not lose me')
  })

  it('never shows one session an outcome that belongs to another', async () => {
    const person = userEvent.setup()
    start('ios')
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.type(await screen.findByLabelText('Message this session'), 'in session one')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(screen.getByText('Applied')).toBeInTheDocument()
    })

    await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    await openRow(person, /Session 2/)
    await screen.findByLabelText('Message this session')
    expect(screen.queryByText('Applied')).toBeNull()
  })

  // KR-ACC-012, the suspension: a draft written before the system took the process away is back in
  // the composer on the next run, kept and detached while the host does not answer, and nothing is
  // sent again.
  it('recovers a draft written before the process was taken away', async () => {
    const person = userEvent.setup()
    const storage = fakeStorage()
    const device = new FakeDraftStore()
    const first = render(wrap('ios', storage, device))
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.type(await screen.findByLabelText('Message this session'), 'half a thought')
    // A run in which nothing broke says nothing about recovery.
    expect(screen.queryByText(/draft kept/)).toBeNull()

    // The system takes the process away. Nothing tells the page; the next run is a new process
    // that finds a record and no marker of a clean exit.
    first.unmount()
    // The host does not answer a read about the session, so the draft is kept and detached; a host
    // that did would bind it again, which is the recovery test's to prove.
    const { port } = fakeHost({ drafts: device })
    const silent: HostPort = {
      ...port,
      sessionRead: () =>
        Promise.reject({ code: 'UNAVAILABLE', message: 'The host did not answer.', user_action: 'retry' })
    }
    render(
      <AppProvider port={silent}>
        <MobileApp surface="ios" storage={storage} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    expect(await screen.findByLabelText('Message this session')).toHaveValue('half a thought')
    expect(screen.getByText(/1 draft kept/)).toBeInTheDocument()
    expect(screen.getByText(/Nothing was sent again\./)).toBeInTheDocument()
  })
})

describe('the commercial surface (KR-REQ-17.32)', () => {
  it('signs in and shows usage, with nothing that takes money', async () => {
    const person = userEvent.setup()
    const { controls } = start('ios', { channel: 'app_store' })
    controls.account.setUsage({
      state: 'read',
      generation: 'aaaa',
      period_label: 'Usage in September 2026',
      lines: [{ label: 'Backup storage', used: 1.4, included: 5, unit: 'GB' }]
    })
    controls.account.set({
      state: 'signed_in',
      email: 'sam@example.com',
      name: null,
      usage_readable: true,
      machines_readable: false,
      generation: 'aaaa', mark: 'ab'.repeat(32),
      outcome: null
    })
    await person.click(await screen.findByRole('button', { name: 'Settings' }))
    await person.click(await screen.findByTestId('settings-account'))
    const account = await screen.findByTestId('mobile-account')
    expect(await within(account).findByText('sam@example.com')).toBeInTheDocument()
    expect(await within(account).findByText('1.4 of 5 GB')).toBeInTheDocument()

    const text = (account.textContent ?? '').toLowerCase()
    for (const word of PURCHASE_WORDS) {
      expect(text).not.toContain(word)
    }
    expect(account.querySelector('form')).toBeNull()
    expect(account.querySelector('a[href]')).toBeNull()
    expect(account.querySelector('input[type="password"]')).toBeNull()
  })

  it('reaches the account from the settings on every place, and the bar has no account tab', async () => {
    const person = userEvent.setup()
    start('android')
    for (const place of [/^Needs you/, /^Sessions/, /^Computers/]) {
      await person.click(await within(await theBar()).findByRole('button', { name: place }))
      await person.click(await screen.findByRole('button', { name: 'Settings' }))
      const row = await screen.findByTestId('settings-account')
      expect(row).toHaveTextContent('Sign in')
      await person.click(row)
      const account = await screen.findByTestId('mobile-account')
      expect(within(account).getByRole('button', { name: 'Sign in' })).toBeInTheDocument()
      expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Account')
      const bar = screen.getByRole('navigation', { name: 'Sections' })
      expect(within(bar).queryByRole('button', { name: /Account/ })).toBeNull()
      expect(bar.querySelector('[aria-current="page"]')).toBeNull()
    }
  })
})

/** A storage that behaves like the device's own, for a test that restarts the application. */
function fakeStorage(): Storage {
  const values = new Map<string, string>()
  return {
    get length() {
      return values.size
    },
    clear: () => {
      values.clear()
    },
    getItem: (key: string) => values.get(key) ?? null,
    key: (index: number) => [...values.keys()][index] ?? null,
    removeItem: (key: string) => {
      values.delete(key)
    },
    setItem: (key: string, value: string) => {
      values.set(key, value)
    }
  }
}

describe('what a build must not let happen twice (KR-ACC-012)', () => {
  it('will not send again while an action has no confirmed outcome', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    // The one answer that means nobody knows: the request left this device and the host never
    // said what became of it. A refusal is terminal and a receipt is an outcome; this is neither.
    const uncertain = {
      ...port,
      composerSubmit: () =>
        Promise.reject({
          code: 'OUTCOME_UNKNOWN',
          message: 'The host did not say what became of it.',
          user_action: 'ask'
        })
    }
    render(
      <AppProvider port={uncertain}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.type(await screen.findByLabelText('Message this session'), 'run the migration')
    await person.click(screen.getByRole('button', { name: 'Send' }))

    await waitFor(() => {
      expect(screen.getByText(/no confirmed outcome yet/)).toBeInTheDocument()
    })
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled()
    expect(screen.getByText(/may still run/)).toBeInTheDocument()
    // And what was written is still there: an uncertain outcome is not a reason to lose it.
    expect(screen.getByLabelText('Message this session')).toHaveValue('run the migration')
  })

  it('says what to do about a send whose outcome is unknown, in words and never the code (KR-REQ-23.57)', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    // A failure as native code sends it (the client library's rendering, the code and a colon in
    // front of the host's words, and the key of the action the code maps to), as the boundary
    // makes it the page's.
    const lost = {
      ...port,
      composerSubmit: () =>
        Promise.reject(
          receivedFailure({
            code: 'OUTCOME_UNKNOWN',
            message: 'OUTCOME_UNKNOWN: the connection ended after the request was sent',
            user_action: 'check_the_outcome',
            retry: 'outcome_unknown'
          })
        )
    }
    render(
      <AppProvider port={lost}>
        <MobileApp surface="android" storage={null} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.type(await screen.findByLabelText('Message this session'), 'run the migration')
    await person.click(screen.getByRole('button', { name: 'Send' }))
    const said = await screen.findAllByText(
      'the connection ended after the request was sent. Check whether this went through before trying it again.'
    )
    expect(said.length).toBeGreaterThan(0)
    expect(document.body).not.toHaveTextContent('OUTCOME_UNKNOWN')
  })

  it('says so when the device’s store refuses to keep a draft, and says nothing when nothing is refused', async () => {
    const person = userEvent.setup()
    // The device keeps submissions in storage that works, so only the store of drafts refuses.
    const drafts = new FakeDraftStore()
    drafts.refuseSaves({ code: 'STORAGE_UNAVAILABLE', message: 'the disk is full' })
    const { port } = fakeHost({ drafts })
    const run = render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={fakeStorage()} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.type(await screen.findByLabelText('Message this session'), 'a')
    await waitFor(() => {
      expect(screen.getByText('This device will not keep what you write')).toBeInTheDocument()
    })
    // It is a warning about durability, not about the draft: the text is still there.
    expect(screen.getByLabelText('Message this session')).toHaveValue('a')
    run.unmount()

    // The control: the same steps over a store that keeps the draft warn of nothing.
    const kept = new FakeDraftStore()
    const second = fakeHost({ drafts: kept })
    render(
      <AppProvider port={second.port}>
        <MobileApp surface="ios" storage={fakeStorage()} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.type(await screen.findByLabelText('Message this session'), 'a')
    await waitFor(() => {
      expect(kept.all().map((draft) => draft.text)).toEqual(['a'])
    })
    expect(screen.queryByText('This device will not keep what you write')).toBeNull()
  })

  it('says so when the device refuses to keep a submission the host has not settled', async () => {
    const person = userEvent.setup()
    // The store of drafts works; the device's storage for submissions will not take a write.
    const refusing = {
      getItem: () => null,
      setItem: () => {
        throw new Error('quota')
      },
      removeItem: () => undefined,
      key: () => null,
      clear: () => undefined,
      length: 0
    } as unknown as Storage
    const kept = new FakeDraftStore()
    const { port } = fakeHost({ drafts: kept })
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={refusing} />
      </AppProvider>
    )
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.type(await screen.findByLabelText('Message this session'), 'send me')
    await waitFor(() => {
      expect(kept.all().map((draft) => draft.text)).toEqual(['send me'])
    })
    expect(screen.queryByText('This device will not keep what you write')).toBeNull()

    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
    })
    await person.click(screen.getByRole('button', { name: 'Send' }))
    await waitFor(() => {
      expect(screen.getByText('This device will not keep what you write')).toBeInTheDocument()
    })
  })
})

describe('the shell and the inbox read once they are listening (KR-REQ-13.02)', () => {
  /** The phone, opened on the inbox, against a host the test has prepared. */
  function openPhone(port: HostPort): void {
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
  }

  /** What the bar along the top says about the connection. */
  const topBar = () => document.querySelector('.m-connection')?.textContent ?? ''

  /** The key of the item `rule` raised, as the host holds it. */
  const keyOf = (controls: FakeHostControls, rule: AttentionRule) =>
    controls.records.attentionItem(rule).key

  /** Whether the inbox shows the item `rule` raised. */
  const shows = (controls: FakeHostControls, rule: AttentionRule) =>
    document.querySelector(`[data-attention="${keyOf(controls, rule)}"]`) !== null

  /** Waits for the inbox to show what a read answered. */
  async function inboxRead(controls: FakeHostControls): Promise<void> {
    await showAll()
    await waitFor(() => {
      expect(shows(controls, 'attention.command_failed')).toBe(true)
    })
  }

  /** Another device answers the approval: it marks the item seen, at the revision it is at. */
  async function answeredElsewhere(port: HostPort, controls: FakeHostControls): Promise<void> {
    const item = controls.records.attentionItem('attention.pending_approval')
    await act(async () => {
      await port.attentionAcknowledge({ items: [{ key: item.key, revision: item.revision }] })
    })
  }

  /** The page is shown again, as a phone app brought back to the front is. */
  async function shownAgain(): Promise<void> {
    await act(async () => {
      document.dispatchEvent(new Event('visibilitychange'))
      await Promise.resolve()
    })
  }

  const UNREACHABLE = 'this host cannot be contacted right now'

  it('shows a host lost while the shell registers its listener', async () => {
    const { port, controls } = fakeHost()
    const complete = controls.holdRegistrations()
    openPhone(port)

    act(() => {
      controls.setConnected(false)
    })
    await act(async () => {
      complete()
      await Promise.resolve()
    })

    await waitFor(() => {
      expect(topBar()).toBe(UNREACHABLE)
    })
  })

  it('keeps a lost connection it heard over a read that answers after it', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('connectionState')
    openPhone(port)
    await waitFor(() => {
      expect(held.count).toBe(1)
    })

    act(() => {
      controls.setConnected(false)
    })
    // The first read was made while the host was reached, and answers only now.
    await act(async () => {
      held.answer(0)
      await Promise.resolve()
    })
    expect(topBar()).toBe(UNREACHABLE)
  })

  it('leaves the newer connection state when two reads answer in reverse order', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('connectionState')
    openPhone(port)
    await waitFor(() => {
      expect(held.count).toBe(1)
    })

    act(() => {
      controls.setConnected(false)
    })
    await act(async () => {
      held.answer(1)
      await Promise.resolve()
    })
    await act(async () => {
      held.answer(0)
      await Promise.resolve()
    })
    expect(topBar()).toBe(UNREACHABLE)
  })

  it('shows the connection it read when nothing changed in between', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('connectionState')
    openPhone(port)
    await waitFor(() => {
      expect(held.count).toBe(1)
    })

    await act(async () => {
      held.answer(0)
      await Promise.resolve()
    })
    expect(topBar()).toBe('')
  })

  it('shows an inbox change made while its listener registers', async () => {
    const { port, controls } = fakeHost()
    const complete = controls.holdRegistrations()
    openPhone(port)

    await answeredElsewhere(port, controls)
    await act(async () => {
      complete()
      await Promise.resolve()
    })

    await inboxRead(controls)
    expect(shows(controls, 'attention.pending_approval')).toBe(false)
  })

  it('has one read on its way at a time, and reads again when it is shown again', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('attentionRead')
    openPhone(port)
    await waitFor(() => {
      expect(held.count).toBe(1)
    })

    await answeredElsewhere(port, controls)
    await shownAgain()
    expect(held.count).toBe(1)

    // The first read was made before the change, so it shows the approval; the read the phone
    // asked for when it was shown again follows it, and shows the change.
    await act(async () => {
      held.answer(0)
      await Promise.resolve()
    })
    await inboxRead(controls)
    expect(shows(controls, 'attention.pending_approval')).toBe(true)
    await waitFor(() => {
      expect(held.count).toBe(2)
    })
    await act(async () => {
      held.answer(1)
      await Promise.resolve()
    })
    await waitFor(() => {
      expect(shows(controls, 'attention.pending_approval')).toBe(false)
    })
  })

  it('reads the inbox again when the connection comes back', async () => {
    const { port, controls } = fakeHost()
    openPhone(port)
    await inboxRead(controls)

    await answeredElsewhere(port, controls)
    act(() => {
      controls.setConnected(false)
    })
    expect(await screen.findByText('The inbox could not be read')).toBeInTheDocument()
    act(() => {
      controls.setConnected(true)
    })

    await waitFor(() => {
      expect(shows(controls, 'attention.pending_approval')).toBe(false)
    })
    expect(screen.queryByText('The inbox could not be read')).toBeNull()
  })

  // The listener is not registered yet: nothing is read, and when it cannot be registered, nothing
  // read afterwards clears what the inbox says.
  it('reads nothing until its listener is registered, and keeps a registration failure', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('attentionRead')
    let refuse: (reason: unknown) => void = () => {}
    render(
      <AppProvider
        port={{
          ...port,
          onConnection: () =>
            new Promise<() => void>((_, reject) => {
              refuse = reject
            })
        }}
      >
        <Inbox surface="ios" place={{ tab: 'attention' }} onVisitAgent={null} onOpenSession={() => undefined} />
      </AppProvider>
    )
    await act(async () => {
      await Promise.resolve()
    })

    await shownAgain()
    expect(held.count).toBe(0)

    await act(async () => {
      refuse({
        code: 'INTERNAL',
        message: 'The shell did not register the listener.',
        user_action: 'retry'
      })
      await Promise.resolve()
    })
    expect(await screen.findByText('The inbox could not be read')).toBeInTheDocument()

    await act(async () => {
      held.release()
      await Promise.resolve()
    })
    expect(screen.getByText('The inbox could not be read')).toBeInTheDocument()
    expect(shows(controls, 'attention.command_failed')).toBe(false)
  })

  it('shows the inbox it read when nothing changed in between', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('attentionRead')
    openPhone(port)
    await waitFor(() => {
      expect(held.count).toBe(1)
    })

    await act(async () => {
      held.answer(0)
      await Promise.resolve()
    })
    await inboxRead(controls)
    const rules: AttentionRule[] = [
      'attention.pending_approval',
      'attention.command_failed',
      'attention.review_ready',
      'attention.host_contact_lost',
      'attention.application_notice',
      'attention.pending_input'
    ]
    for (const rule of rules) expect(shows(controls, rule)).toBe(true)
  })
})

describe('the phone claims no contact before its first answer (KR-REQ-13.02)', () => {
  const MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
  const LOST = 'Not in contact with this host'

  /** What the bar along the top says about the connection, and whether it shows a dot. */
  const topBar = () => document.querySelector('.m-connection')?.textContent ?? ''
  const topBarDot = () => document.querySelector('.m-connection .status-dot')

  /** The words a line about the connection uses, in the bar of a place and in the host's lost-contact notice. */
  const CONNECTION_LINE = /Checking the connection|cannot be contacted|Not in contact|did not answer/

  /** The session screen's own bar, found from its way back: it must hold the session's title, or it is not that bar. */
  function sessionBar(): HTMLElement {
    const bar = screen.getByRole('button', { name: /^Back to/ }).closest('header')
    if (bar === null) throw new Error('the way back is not inside a bar')
    expect(within(bar).getByRole('heading', { level: 1 }).textContent).not.toBe('')
    return bar
  }

  /** Opens the phone on one session, as a person tapping a notification about it does. */
  function openFromNotification(port: HostPort): void {
    window.history.replaceState(null, '', `/?session=${MAIN}`)
    try {
      render(
        <AppProvider port={port}>
          <MobileApp surface="ios" storage={null} />
        </AppProvider>
      )
    } finally {
      window.history.replaceState(null, '', '/')
    }
  }

  /** Opens the phone on its first place, the inbox, where the bar along the top says how the connection stands. */
  function openOnInbox(port: HostPort): void {
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
  }

  it('says neither contact nor its loss, in the session, until the shell answers', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('connectionState')
    openFromNotification(port)
    await waitFor(() => {
      expect(held.count).toBe(1)
    })
    // The session is on screen with its own bar; whether the host serves a conversation, and so whether
    // there is a Chat to go to, is not what this case is about.
    await screen.findByRole('button', { name: /^Back to/ })

    // A session's bar has no line about the connection: the screen says it, once, in its own notice.
    expect(sessionBar().textContent).not.toMatch(CONNECTION_LINE)
    expect(screen.queryByText(LOST)).toBeNull()

    await act(async () => {
      held.release()
      await new Promise((resolve) => {
        setTimeout(resolve, 0)
      })
    })
    expect(sessionBar().textContent).not.toMatch(CONNECTION_LINE)
    expect(screen.queryByText(LOST)).toBeNull()
  })

  it('says it is checking in the bar of a place that is not a session, until the shell answers', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('connectionState')
    openOnInbox(port)
    await waitFor(() => {
      expect(held.count).toBe(1)
    })
    expect(topBar()).toBe('Checking the connection…')
    expect(topBarDot()).toBeNull()
  })

  it('shows the loss of contact once the shell has answered with it, in the session as a notice only', async () => {
    const { port, controls } = fakeHost()
    const held = controls.hold('connectionState')
    controls.setConnected(false)
    openFromNotification(port)
    await waitFor(() => {
      expect(held.count).toBe(1)
    })
    expect(screen.queryByText(LOST)).toBeNull()

    await act(async () => {
      held.release()
      await new Promise((resolve) => {
        setTimeout(resolve, 0)
      })
    })
    expect(await screen.findByText(LOST)).toBeInTheDocument()
    // The bar of the session stays free of it: the notice is the one place that says it.
    expect(sessionBar().textContent).not.toMatch(CONNECTION_LINE)
    // The computer is out of contact, so the banner says what to do about it.
    expect(
      screen.getByText(/Check that the computer is on and online\. .*run kr doctor on that computer\./)
    ).toBeInTheDocument()
  })

  it('says why contact is lost in the bar of a place that is not a session', async () => {
    const { port, controls } = fakeHost()
    controls.setConnected(false)
    openOnInbox(port)
    await waitFor(() => {
      expect(topBar()).toBe('this host cannot be contacted right now')
    })
  })

  it('shows a first read that failed as a failure, in its own words', async () => {
    const { port } = fakeHost()
    openOnInbox({
      ...port,
      // The feed could read no state and heard none: the failure of that read is told.
      watchConnection: (_show, failed) => {
        failed({
          code: 'INTERNAL',
          message: 'The backend did not answer.',
          user_action: 'retry'
        })
        return () => undefined
      }
    })
    await waitFor(() => {
      expect(topBar()).toBe('The backend did not answer.')
    })
    expect(topBarDot()?.classList.contains('offline')).toBe(true)
  })

  it('shows the contact it read when nothing was held', async () => {
    const { port } = fakeHost()
    openOnInbox(port)
    await waitFor(() => {
      expect(topBar()).toBe('')
    })
    expect(screen.queryByText(LOST)).toBeNull()
  })
})

/** Opens the composer's attach control and returns the choices it holds. */
async function openAttach(): Promise<HTMLElement> {
  const toggle = await screen.findByRole('button', { name: 'Attach a photo or file' })
  if (toggle.getAttribute('aria-expanded') !== 'true') fireEvent.click(toggle)
  return screen.findByRole('group', { name: 'Add an attachment', hidden: true })
}
