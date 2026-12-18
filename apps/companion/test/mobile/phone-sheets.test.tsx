/**
 * Every sheet of the phone stands in the stack of open surfaces while it is open: at its own layer,
 * under what lies over it and over what lies under it. The platform's Back closes it, and a sheet that
 * its own control closes leaves the stack, so that the next Back goes on to what lies under it.
 *
 * The table names each sheet that the phone draws. A new sheet in the phone's
 * sources fails the first case until it is named here, and each named sheet is driven through its own
 * component in the second.
 */

import { readFileSync, readdirSync } from 'node:fs'
import { cwd } from 'node:process'

import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useLayoutEffect, type ReactNode } from 'react'
import ts from 'typescript'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider, useApp } from '../../src/app/state'
import { BACK_LAYER, BackStackProvider, useBackItem } from '../../src/components/back-stack'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { AgentSetup } from '../../src/mobile/session/AgentSetup'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { AttachControl } from '../../src/mobile/session/AttachControl'
import { CloseSession } from '../../src/mobile/session/CloseSession'
import { createPressRecord, SendControl } from '../../src/mobile/session/SendControl'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { stoodStill } from '../answers-stood-still'

/** Puts back what `cutRows` replaced. */
let restoreRows: () => void = () => undefined

afterEach(() => {
  cleanup()
  restoreRows()
  restoreRows = () => undefined
})

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const MESSAGE = 'The words that the sheet of a message holds.'
const QUESTION_CARD = /Review\. .*A question is waiting for an answer\./
const INVITATION = /Studio shared session 3 with you\./

const noop = (): void => undefined
const nowhere = (): HTMLElement | null => null

/** What a sheet is drawn in: the host, and the application's providers with the stack and its probes. */
interface Scene {
  readonly port: HostPort
  readonly controls: FakeHostControls
  /** Puts `children` in the providers and the stack, with the probes standing beside the sheet's layer. */
  readonly frame: (children: ReactNode) => ReactNode
}

interface PhoneSheet {
  readonly name: string
  /** The source that draws it, by its path under `src/mobile`. */
  readonly file: string
  readonly layer: number
  /** The name of the control in the sheet that closes it. */
  readonly cross: string
  /** Draws what the sheet belongs to, and does what a person does to open it. */
  readonly show: (scene: Scene) => Promise<void>
}

/** One item of the stack that records its Back and closes nothing: it stands where a case puts it. */
function Probe({
  layer,
  name,
  calls
}: {
  readonly layer: number
  readonly name: string
  readonly calls: string[]
}): ReactNode {
  useBackItem(layer, true, () => {
    calls.push(name)
  })
  return null
}

/** The session screen's opening, which the control for a session's actions is drawn under. */
function Opened({ port, token }: { readonly port: HostPort; readonly token: string }): ReactNode {
  const { openings } = useApp()
  useLayoutEffect(() => {
    void port.openSession({ sessionId: SESSION, grantId: null, opening: token })
    openings.begin(SESSION, token, null, Date.now())
    return () => {
      openings.end(SESSION, token)
    }
  }, [port, openings, token])
  return null
}

/** The session screen, which draws the conversation and the sheet that holds all the words of one entry. */
function SessionScreen(): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={SESSION}
      grantId={null}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={noop}
    />
  )
}

/** Makes every row that is cut at twelve lines read as cut, as a long message is: jsdom measures no layout. */
function cutRows(): () => void {
  const inner = vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function (this: HTMLElement) {
    return this.parentElement?.classList.contains('m-clip') === true ? 1000 : 0
  })
  const room = vi.spyOn(Element.prototype, 'clientHeight', 'get').mockImplementation(function (this: Element) {
    return this.classList.contains('m-clip') ? 100 : 0
  })
  return () => {
    inner.mockRestore()
    room.mockRestore()
  }
}

async function keptFile(controls: FakeHostControls) {
  controls.reachAsPhone({ rights: ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] })
  const uploads = controls.pairedUploads
  const keep = async (name: string, key: string) => {
    const file = uploads.send({ name, bytes: new Uint8Array(9) }, SESSION, key)
    uploads.finish(key)
    uploads.keep(SESSION, await file)
  }
  await keep('first.pdf', '8a7b6c50-22bb-4c3d-8e4f-000000000805')
  return { uploads, keep }
}

async function shownFile({ controls, frame }: Scene) {
  const { uploads, keep } = await keptFile(controls)
  render(frame(<SessionScreen />))
  const remove = await screen.findByRole('button', { name: 'Remove first.pdf from this draft' })
  await waitFor(() => expect(remove).toBeEnabled())
  return { keep, remove, uploads }
}

const SHEETS: readonly PhoneSheet[] = [
  {
    name: 'the setup review',
    file: 'session/AgentSetup.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Close setup review',
    async show({ port, controls, frame }) {
      controls.setSetup({
        visit: 'visit', host_device_id: 'studio', environment_id: 'local',
        rows: [{ plugin_id: 'agent', attempt: 'offered', previous_attempt: null, earlier_unknown: false,
          previous: null, label: 'OpenCode', reference: 'offer', status: 'available' }],
        not_found: []
      }, {
        hosts_known: false,
        ceremony: 'passcode',
        requests: [{
          reference: 'review', host_name: 'Studio', title: 'Set up OpenCode', detail: null, value: null,
          facts: [], notice: null, placement: null, statement: null, reading: null, checkable: true,
          expires_at_ms: Date.now() + 60_000
        }]
      }, 'completed')
      render(frame(<AgentSetup activePlugins={[]} port={port} session={SESSION} opening="visit" openings={{ tokenOf: () => 'visit' }} prompt="free" onNotFound={() => undefined} />))
      const button = await screen.findByRole('button', { name: 'Set up OpenCode' })
      const settled = performance.now() + SETTLE_MS + 1
      const clock = vi.spyOn(performance, 'now').mockReturnValue(settled)
      try {
        const press = new MouseEvent('click', { bubbles: true, cancelable: true, detail: 0 })
        Object.defineProperty(press, 'timeStamp', { value: settled })
        fireEvent(button, press)
      } finally {
        clock.mockRestore()
      }
      expect(controls.setupCalls).toEqual([`list:${SESSION}:visit`, 'ask:offer'])
      expect(controls.reviewed).toEqual([])
    }
  },
  {
    name: 'the sheet that starts a session',
    file: 'places/new-session.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Close new session',
    async show({ controls, frame }) {
      controls.withDefaultShell('managed', 'default')
      render(frame(<MobileApp surface="android" storage={null} />))
      await userEvent.click(await screen.findByRole('button', { name: /^Sessions/ }))
      await userEvent.click(await screen.findByTestId('new-session-control'))
    }
  },
  {
    name: 'the sheet that answers a waiting question',
    file: 'needs-you/sheet.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Close item',
    async show({ controls, frame }) {
      controls.reachAsPairedDevice()
      render(frame(<MobileApp surface="android" storage={null} />))
      await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
    }
  },
  {
    name: 'the settings sheet',
    file: 'views/Settings.tsx',
    layer: BACK_LAYER.settings,
    cross: 'Close settings',
    async show({ frame }) {
      render(frame(<MobileApp surface="android" storage={null} />))
      await userEvent.click(await screen.findByRole('button', { name: 'Settings' }))
    }
  },
  {
    name: 'the sheet of the answers kept on the device',
    file: 'views/Inbox.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Close kept answers',
    async show({ controls, frame }) {
      controls.reachAsPairedDevice()
      render(frame(<MobileApp surface="android" storage={null} />))
      // An answer is given while the worker cannot be reached, so the device keeps it.
      await userEvent.click(await screen.findByRole('button', { name: QUESTION_CARD }))
      const question = await screen.findByTestId('question')
      await userEvent.click(within(question).getByRole('radio', { name: 'main' }))
      act(() => {
        controls.questions.setReachable(false)
      })
      await stoodStill()
      await userEvent.click(within(screen.getByTestId('needs-you-foot')).getByRole('button', { name: 'Send answer' }))
      await waitFor(() => {
        expect(document.querySelector('[data-testid="kept-answers"]')).not.toBeNull()
      })
      await userEvent.click(screen.getByRole('button', { name: 'Close item' }))
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull()
      })
      // Contact is back: the place counts the kept answer, and Review opens the sheet that holds it.
      act(() => {
        controls.questions.setReachable(true)
        document.dispatchEvent(new Event('visibilitychange'))
      })
      await waitFor(() => {
        expect(screen.queryByTestId('kept-answers-summary')).not.toBeNull()
      })
      await userEvent.click(screen.getByRole('button', { name: 'Review' }))
    }
  },
  {
    name: 'the sheet that attaches a photo or a file',
    file: 'session/AttachControl.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Close',
    async show({ frame }) {
      render(
        frame(
          <AttachControl
            session="session-one"
            drawn={true}
            disabled={false}
            target={48}
            onPress={noop}
            leaveField={noop}
            focusWhenGone={nowhere}
          >
            {() => <p>Choices</p>}
          </AttachControl>
        )
      )
      await userEvent.click(screen.getByRole('button', { name: 'Attach a photo or file' }))
    }
  },
  {
    name: 'the sheet of invitations',
    file: 'views/Offers.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Close invitation',
    async show({ controls, frame }) {
      controls.reachAsPhone()
      controls.sharing.offer()
      render(frame(<MobileApp surface="android" storage={null} />))
      await userEvent.click(await screen.findByRole('button', { name: INVITATION }))
    }
  },
  {
    name: 'the sheet of a session’s actions',
    file: 'session/CloseSession.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Dismiss the actions',
    async show({ port, frame }) {
      render(
        frame(
          <>
            <Opened port={port} token="opening-one" />
            <CloseSession sessionId={SESSION} visitComputerKey={null} agent={null} holdsClose target={44} onClosed={noop} />
          </>
        )
      )
      await userEvent.click(screen.getByRole('button', { name: 'Session actions' }))
    }
  },
  {
    name: 'the sheet of more ways to send',
    file: 'session/SendControl.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Close',
    async show({ frame }) {
      render(
        frame(
          <SendControl
            sendId="send"
            describedBy={undefined}
            sendDisabled={false}
            onSend={noop}
            fieldEmpty={false}
            steer={{ id: 'steer', testId: 'steer', turn: 'turn', disabled: false, run: noop }}
            queue={null}
            stop={null}
            target={48}
            leaveField={noop}
            onPress={noop}
            typedRef={{ current: false }}
            pressed={createPressRecord()}
            onDropped={noop}
            focusWhenGone={nowhere}
          />
        )
      )
      await userEvent.click(screen.getByRole('button', { name: 'More ways to send' }))
    }
  },
  {
    name: 'the review before clearing draft files',
    file: 'views/MobileSession.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Back to draft',
    async show(scene) {
      const { remove, uploads } = await shownFile(scene)
      uploads.refuseNextEnd({ code: 'DRAFT_CONFLICT', message: 'the draft changed' })
      await userEvent.click(remove)
      const dialog = await screen.findByRole('dialog', { name: 'Review draft files' })
      expect(within(dialog).getByRole('button', { name: 'Clear draft files' })).toBeInTheDocument()
      expect(within(dialog).getByRole('list', { name: 'Files on this draft' })).toHaveTextContent('first.pdf')
      expect(uploads.ended).toEqual([])
    }
  },
  {
    name: 'the review of an earlier prompt',
    file: 'views/MobileSession.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Back to draft',
    async show({ controls, frame }) {
      const { uploads } = await keptFile(controls)
      const { draftId } = uploads.kept(SESSION)
      if (!draftId) throw new Error('Missing file draft')
      const action = '8a7b6c50-22bb-4c3d-8e4f-000000000902'
      // The phone saved the marker before the host received the prompt.
      uploads.capturePrompt(SESSION, draftId, action)
      render(frame(<SessionScreen />))
      await userEvent.click(await screen.findByRole('button', { name: 'Review earlier prompt' }))
      const dialog = await screen.findByRole('dialog', { name: 'Review earlier prompt' })
      expect(within(dialog).getByRole('button', { name: 'Back to draft' })).toHaveFocus()
      expect(controls.readActions).toContain(action)
      expect(controls.submissions).toBe(0)
      expect(uploads.kept(SESSION).submittedActionId).toBe(action)
    }
  },
  {
    name: 'the changed file list after Send',
    file: 'views/MobileSession.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Back to draft',
    async show(scene) {
      const { keep } = await shownFile(scene)
      await keep('second.pdf', '8a7b6c50-22bb-4c3d-8e4f-000000000806')
      await userEvent.type(screen.getByLabelText('Message this session'), 'Read the file')
      await act(async () => { await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 50)) })
      // Anchor the review clock to its mount. The entry spring can finish before the tap guard.
      const start = performance.now()
      const clock = vi.spyOn(performance, 'now').mockReturnValue(start)
      try {
        await userEvent.click(screen.getByRole('button', { name: 'Send' }))
        const dialog = await screen.findByRole('dialog', { name: 'Check files' })
        const list = within(dialog).getByRole('list', { name: 'Files on this draft' })
        expect(Array.from(list.querySelectorAll('bdi'), (file) => file.textContent)).toEqual(['first.pdf', 'second.pdf'])
        const cross = within(dialog).getByRole('button', { name: 'Back to draft' })
        const user = userEvent.setup()
        clock.mockReturnValue(start + SETTLE_MS - 1)
        await user.pointer({ target: cross, keys: '[MouseLeft>]' })
        expect(dialog).toHaveAttribute('data-open', 'true')
        clock.mockReturnValue(start + SETTLE_MS + 1)
        await user.pointer({ target: cross, keys: '[/MouseLeft]' })
        expect(dialog).toHaveAttribute('data-open', 'true')
        expect(scene.controls.submissions).toBe(0)
      } finally {
        clock.mockRestore()
      }
    }
  },
  {
    name: 'the sheet that holds all the words of a message',
    file: 'session/Stream.tsx',
    layer: BACK_LAYER.sheet,
    cross: 'Close this message',
    async show({ controls, frame }) {
      controls.records.appendEntry(SESSION, 'message', MESSAGE)
      restoreRows()
      restoreRows = cutRows()
      render(frame(<SessionScreen />))
      const row = (await screen.findByText(MESSAGE)).closest<HTMLElement>('.m-node')
      expect(row, 'the row that says the message').not.toBeNull()
      if (row === null) return
      await userEvent.click(within(row).getByRole('button', { name: 'Show more of the agent’s message' }))
      await userEvent.click(within(row).getByRole('button', { name: 'Show all' }))
    }
  }
]

/** Every file under `folder`: a name that cannot be listed as a folder is a file. */
function filesUnder(folder: string): string[] {
  let names: string[]
  try {
    names = readdirSync(folder)
  } catch {
    return [folder]
  }
  return names.flatMap((name) => filesUnder(`${folder}/${name}`))
}

/** The `layer` that each `<Sheet>` of a source is given, as written, or null where it is given none. */
function sheetsIn(text: string): (string | null)[] {
  const source = ts.createSourceFile('probe.tsx', text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TSX)
  const found: (string | null)[] = []
  const visit = (node: ts.Node): void => {
    if ((ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) && node.tagName.getText(source) === 'Sheet') {
      const layer = node.attributes.properties.find(
        (attribute): attribute is ts.JsxAttribute =>
          ts.isJsxAttribute(attribute) && attribute.name.getText(source) === 'layer'
      )
      const given = layer?.initializer
      found.push(
        given !== undefined && ts.isJsxExpression(given) && given.expression !== undefined
          ? given.expression.getText(source)
          : null
      )
    }
    ts.forEachChild(node, visit)
  }
  visit(source)
  return found
}

/**
 * The layers at which a file that draws a sheet registers an item for a page of its own. The shared
 * sheet registers every sheet, so no sheet may register itself. The settings sheet's item is for the
 * page inside it, which stands above the sheet; the session's is for Output, which stands below them.
 */
const OWN_PAGE_ITEMS = new Map<string, readonly string[]>([
  ['views/Settings.tsx', ['BACK_LAYER.settingsPage']],
  ['views/MobileSession.tsx', ['BACK_LAYER.page']]
])

/** The layer that each call of the stack's hook names in a source, in source order. */
function itemLayersIn(text: string): string[] {
  return Array.from(text.matchAll(/\buseBackItem\(\s*([^,\s)]+)/g), (match) => match[1])
}

/** What a sheet at `layer` writes for it: nothing at the sheets' own layer, else the name of the layer. */
function layerWritten(layer: number): string | null {
  if (layer === BACK_LAYER.sheet) return null
  const named = Object.entries(BACK_LAYER).find(([, value]) => value === layer)
  return `BACK_LAYER.${named?.[0] ?? String(layer)}`
}

/** The phone's own sources, by their path under `src/mobile`. The tests run from the interface's folder. */
function phoneSources(): { readonly file: string; readonly text: string }[] {
  const root = `${cwd()}/src/mobile`
  return filesUnder(root)
    .filter((file) => file.endsWith('.tsx'))
    .map((file) => ({ file: file.slice(root.length + 1), text: readFileSync(file, 'utf8') }))
}

describe('the sheets that the phone draws', () => {
  it('are named here, drawn once each, and none of them asks to stand in the stack itself', () => {
    const drawn = phoneSources().flatMap(({ file, text }) => sheetsIn(text).map((layer) => ({ file, layer })))
    expect(drawn.map(({ file }) => file).sort()).toEqual(SHEETS.map(({ file }) => file).sort())
    for (const sheet of SHEETS) {
      // A source can draw more than one sheet. Match each occurrence once, in source order.
      const index = drawn.findIndex(({ file }) => file === sheet.file)
      expect(drawn[index]?.layer, `${sheet.name}: its layer`).toBe(layerWritten(sheet.layer))
      drawn.splice(index, 1)
    }
    // The shared sheet registers every sheet; a sheet that called the hook too would be in the stack twice.
    // A file that draws a sheet registers only the page item named above, if it has one.
    for (const { file, text } of phoneSources()) {
      if (SHEETS.some((sheet) => sheet.file === file)) {
        expect(itemLayersIn(text), `${file} registers no item for a sheet`).toEqual(OWN_PAGE_ITEMS.get(file) ?? [])
      }
    }
  })

  it('are read from a source with the layer that each is given', () => {
    expect(
      sheetsIn(
        [
          'const a = <Sheet open title="A" closeLabel="x" onClose={f}>b</Sheet>',
          'const c = <Sheet open title="C" closeLabel="x" layer={BACK_LAYER.settings} onClose={f} />',
          'const d = <AnswerSheet open />'
        ].join('\n')
      )
    ).toEqual([null, 'BACK_LAYER.settings'])
  })
})

/** Presses the platform's Back, as the host delivers it to the page. */
function pressBack(controls: FakeHostControls): void {
  act(() => {
    controls.pressBack()
  })
}

/**
 * Draws a sheet of the phone in the stack, opens it, and waits until it is at rest. A probe stands at the
 * layer under the sheet's own, and, where `over` is set, one at the layer over it.
 */
async function opened(sheet: PhoneSheet, over: boolean) {
  const { port, controls } = fakeHost()
  const calls: string[] = []
  const frame = (children: ReactNode): ReactNode => (
    <AppProvider port={port}>
      <BackStackProvider source={port}>
        <Probe layer={sheet.layer - 1} name="under" calls={calls} />
        {over ? <Probe layer={sheet.layer + 1} name="over" calls={calls} /> : null}
        {children}
      </BackStackProvider>
    </AppProvider>
  )
  await sheet.show({ port, controls, frame })
  const dialog = await screen.findByRole('dialog')
  await waitFor(() => {
    expect(dialog).toHaveAttribute('data-presentation', 'here')
  })
  return { dialog, controls, calls }
}

describe('each sheet of the phone', () => {
  it.each(SHEETS)(
    '$name stands in the stack at its layer, closes on a Back, and leaves the stack when its own control closes it',
    async (sheet) => {
      // The sheet stands between the item over it and the item under it, whatever the order of drawing.
      const first = await opened(sheet, true)
      pressBack(first.controls)
      expect(first.calls, 'the item over the sheet is asked first').toEqual(['over'])
      expect(first.dialog).toHaveAttribute('data-open', 'true')
      // The next Back closes the sheet by its own close and does not reach what is under it.
      pressBack(first.controls)
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull()
      })
      expect(first.calls, 'the Back that closed the sheet reached nothing else').toEqual(['over'])
      // With the sheet gone the stack is read afresh: the item over its place, then the one under it.
      pressBack(first.controls)
      pressBack(first.controls)
      expect(first.calls).toEqual(['over', 'over', 'under'])
      expect(first.controls.appLeft.count).toBe(0)
      pressBack(first.controls)
      expect(first.controls.appLeft.count, 'a Back with nothing left leaves the application').toBe(1)

      // Closed by its own control, the sheet takes its item with it: the next Back is for what is under.
      cleanup()
      const second = await opened(sheet, false)
      if (sheet.name === 'the changed file list after Send') {
        await act(async () => { await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 50)) })
        expect(second.calls).toEqual([])
        expect(second.dialog).toHaveAttribute('data-open', 'true')
      }
      await userEvent.click(within(second.dialog).getByRole('button', { name: sheet.cross }))
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull()
      })
      pressBack(second.controls)
      expect(second.calls, 'the Back after the cross goes to the item under the sheet').toEqual(['under'])
      expect(second.controls.appLeft.count).toBe(0)
      pressBack(second.controls)
      expect(second.controls.appLeft.count).toBe(1)
    },
    30_000
  )
})
