/**
 * The phone's screens for files sent to a host it is paired with (KR-REQ-13.12, 13.17, 23.41): the
 * composer shows where each file stands in words and with a bar, each refusal says what to do, a
 * cancel is shown only from its answer, and the files bound to the draft go with the prompt that
 * names it. The host is the scripted one, which keeps an upload open until a test moves it on.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { createRef, useImperativeHandle, type Ref } from 'react'

import type { ActionRight, Receipt } from '@kalareach/protocol'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost, type FakeHostControls } from '../../src/host/fake'
import { receivedFailure } from '../../src/host/tauri'
import { restore } from '../../src/mobile/model/lifecycle'
import { SUBMISSIONS_KEY, deviceStore } from '../../src/mobile/model/store'
import { MobileApp } from '../../src/mobile/MobileApp'
import { SETTLE_MS } from '../../src/mobile/session/settle'
import { openRow } from './open-row'
import { handedLimit } from '../../src/mobile/model/media'
import type { AccountView } from '../../src/model/account'
import { UNREADABLE_WORDS, needsDraftClear, type Phase } from '../../src/model/paired-uploads'
import { UploadRowView } from '../../src/mobile/components/upload-row'
import * as words from '../../src/model/transfer-words'
import { technicalWordText } from '../technical-word-text'
import { anyFileInput, attachControl } from './attach'
import bindParams from '../../src-tauri/tests/fixtures/paired-bind-params.json'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

/** An account signed in, which the page reads and whose mark every command of its own carries. */
const signedIn = (mark: string): AccountView => ({
  state: 'signed_in',
  email: null,
  name: null,
  usage_readable: false,
  machines_readable: false,
  generation: 'g',
  mark,
  outcome: null
})
const RIGHTS = ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] as const

afterEach(cleanup)

// The sheet hands the focus back in a clean-up that React runs after the sheet has left the page,
// so a check made the moment the sheet is gone can come first on a loaded machine.
const composerLineHasFocus = () =>
  waitFor(() => expect(document.querySelector('.ms-composer-line')).toHaveFocus(), { timeout: 3000 })

// The test environment's `File` does not read itself; a phone's web view does.
if (typeof File.prototype.arrayBuffer !== 'function') {
  File.prototype.arrayBuffer = function arrayBuffer(this: File): Promise<ArrayBuffer> {
    return new Promise((resolve, reject) => {
      const reader = new FileReader()
      reader.onload = () => {
        resolve(reader.result as ArrayBuffer)
      }
      reader.onerror = () => {
        reject(new Error('the file was not read'))
      }
      reader.readAsArrayBuffer(this)
    })
  }
}

type Stores = Pick<ReturnType<typeof useApp>, 'drafts' | 'uploads'>

function Probe({ storesRef }: { storesRef: Ref<Stores> }): null {
  const { drafts, uploads } = useApp()
  useImperativeHandle(storesRef, () => ({ drafts, uploads }), [drafts, uploads])
  return null
}

async function mountPhone(port: ReturnType<typeof fakeHost>['port'], surface: 'ios' | 'android', storage: Storage | null = null) {
  const storesRef = createRef<Stores>()
  render(
    <AppProvider port={port} uploadPollMs={10}>
      <Probe storesRef={storesRef} />
      <MobileApp surface={surface} storage={storage} />
    </AppProvider>
  )
  const person = userEvent.setup({ applyAccept: false })
  await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
  await openRow(person)
  await attachControl()
  if (storesRef.current === null) throw new Error('the stores were not read')
  return { person, ...storesRef.current }
}

async function open(rights: readonly ActionRight[] = RIGHTS, surface: 'ios' | 'android' = 'ios') {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights })
  return { controls, port, ...(await mountPhone(port, surface)) }
}

function filesInput(): HTMLInputElement {
  return anyFileInput()
}

async function pick(person: ReturnType<typeof userEvent.setup>, name = 'report.pdf', size = 12): Promise<void> {
  await person.upload(filesInput(), new File([new Uint8Array(size)], name, { type: 'application/pdf' }))
}

/** An action that stands behind Send's panel: the control, with the panel opened if it is shut. */
async function reach(person: ReturnType<typeof userEvent.setup>, name: string): Promise<HTMLElement> {
  const found = screen.queryByRole('button', { name })
  if (found !== null) return found
  const more = await screen.findByRole('button', { name: 'More ways to send' })
  if (more.getAttribute('aria-expanded') !== 'true') await person.click(more)
  return screen.findByRole('button', { name })
}

const line = () => screen.getByTestId('upload-line').textContent
const lineOfFile = (name: string) =>
  within(screen.getAllByTestId('m-upload').find((row) => within(row).queryByText(technicalWordText(name)) !== null) as HTMLElement)

/** The names of the files that the page has read so far, in the order it read them: `reading` spies on the read of a picked file. */
const readNames = (reading: { mock: { contexts: unknown[] } }) => reading.mock.contexts.map((file) => (file as File).name)

/** Waits until `count` files have started, and answers the key of the last of them. What had started is for the case to assert. */
async function started(controls: FakeHostControls, count = 1) {
  await waitFor(() => {
    expect(controls.pairedUploads.started.length).toBeGreaterThanOrEqual(count)
  })
  return controls.pairedUploads.started[count - 1]?.key ?? ''
}

describe('a file picked on a phone paired with a host', () => {
  it('is checked with the host at once, with a way to cancel it, and names the session it is for', async () => {
    const { controls, person } = await open()
    await pick(person)
    const key = await started(controls)
    expect(line()).toBe('Checking with the host')
    expect(screen.getByRole('button', { name: 'Cancel sending report.pdf' })).toBeInTheDocument()
    expect(key).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
    expect(controls.pairedUploads.started[0]).toMatchObject({ name: 'report.pdf', byteLen: 12, sessionId: SESSION })
  })

  it('starts nothing for a file the person cancelled before the page had read it', async () => {
    const { controls, person } = await open()
    // The page reads the file before the application hears of it, and the card is on the screen,
    // with its Cancel, all that while.
    let release: () => void = () => undefined
    const read = new Promise<void>((resolve) => {
      release = resolve
    })
    const reading = vi.spyOn(File.prototype, 'arrayBuffer').mockImplementation(() => read.then(() => new ArrayBuffer(12)))
    try {
      await pick(person)
      await person.click(screen.getByRole('button', { name: 'Cancel sending report.pdf' }))
      await waitFor(() => {
        expect(line()).toBe('Cancelled.')
      })
      release()
      // Long enough for the read to end and the upload, were it to start, to reach the host.
      await new Promise((resolve) => setTimeout(resolve, 100))
      expect(controls.pairedUploads.started).toHaveLength(0)
      expect(line()).toBe('Cancelled.')
    } finally {
      reading.mockRestore()
    }
  })

  it('shows how far it is in words and in a bar, follows a lost connection, and ends added to the draft', async () => {
    const { controls, person } = await open()
    await pick(person)
    const key = await started(controls)
    const host = controls.pairedUploads

    act(() => {
      host.progress(key, 3, 12)
    })
    await waitFor(() => {
      expect(line()).toBe('Sending, 25%')
    })
    const bar = screen.getByRole('progressbar', { name: 'Sending report.pdf' })
    expect(bar).toHaveAttribute('aria-valuenow', '25')

    act(() => {
      host.pause(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Paused: the host is out of reach. Sending resumes when contact returns.')
    })
    act(() => {
      host.resume(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Resuming at chunk 4 of 12')
    })
    act(() => {
      host.publishing(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Finishing with the host')
    })
    act(() => {
      host.finish(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    expect(screen.getByText('report.pdf is sent and added to this draft.')).toBeInTheDocument()
    expect(screen.getByText('12 bytes')).toBeInTheDocument()
    expect(host.binds).toHaveLength(1)
    expect(host.binds[0]).toMatchObject({ session_id: SESSION })
    expect(screen.queryByRole('progressbar')).toBeNull()
  })

  it('adds the file with the bind the application reads, which names the session and no application', async () => {
    const { controls, person } = await open()
    // The session's agent has been read, so the draft is written for one conversation.
    await screen.findByText('Looking into why the reconnect test is flaky.')
    await pick(person)
    const key = await started(controls)
    act(() => {
      controls.pairedUploads.finish(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    // `src-tauri/tests/fixtures/paired-bind-params.json` is what the application's own case decodes
    // and sends through a host; the transfer is the one the scripted host made.
    expect({ ...controls.pairedUploads.binds[0], transfer_id: bindParams.transfer_id }).toEqual(bindParams)
    // A paired host gives no path for a file, so no card offers to ask for one.
    expect(screen.queryByTestId('attachment-paths')).toBeNull()
  })

  it('shows a cancel only as it is answered: under way first, then what the host released', async () => {
    const { controls, person } = await open()
    await pick(person)
    await started(controls)
    controls.pairedUploads.holdCancels()
    await person.click(screen.getByRole('button', { name: 'Cancel sending report.pdf' }))
    await waitFor(() => {
      expect(line()).toBe('Cancelling')
    })
    // The control keeps its place, and does nothing again while the host has not answered.
    await person.click(screen.getByRole('button', { name: 'Cancel sending report.pdf' }))
    expect(controls.pairedUploads.cancels).toHaveLength(1)
    expect(line()).not.toMatch(/released/)
    act(() => {
      controls.pairedUploads.releaseCancels()
    })
    await waitFor(() => {
      expect(line()).toBe('Cancelled. The host released 12 bytes.')
    })
    expect(screen.getByRole('button', { name: 'Remove report.pdf' })).toBeInTheDocument()
  })

  it('says a file already sent in full and kept by the host was not cancelled, and adds it', async () => {
    const { controls, person } = await open()
    await pick(person)
    await started(controls)
    controls.pairedUploads.answerCancelsWith('published')
    await person.click(screen.getByRole('button', { name: 'Cancel sending report.pdf' }))
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    expect(screen.getByTestId('upload-note')).toHaveTextContent(
      'This file was already sent in full and the host keeps it: it was not cancelled'
    )
  })

  it.each([
    ['too many open', { code: 'PERMISSION_DENIED', message: words.TOO_MANY_OPEN }, words.sentence(words.TOO_MANY_OPEN)],
    ['an earlier host', { code: 'UNSUPPORTED_CAPABILITY', message: 'unknown method' }, words.EARLIER_HOST],
    ['staging full', { code: 'QUOTA_EXCEEDED', message: 'staging holds 1 of 2 bytes' }, words.NO_ROOM],
    ['the file changed', { code: 'ATTACHMENT_INTEGRITY', message: 'changed' }, words.FILE_CHANGED],
    ['no right', { code: 'PERMISSION_DENIED', message: 'not allowed' }, words.NO_RIGHT_TO_SEND],
    ['another refusal', { code: 'RATE_LIMITED', message: 'slow down' }, 'Slow down']
  ])('says what to do when the host refuses with %s', async (_name, failure, shown) => {
    const { controls, person } = await open()
    controls.pairedUploads.refuseNext(failure)
    await pick(person)
    await waitFor(() => {
      expect(line()).toBe(shown)
    })
    expect(screen.getByText(`report.pdf was not sent: ${shown}`)).toBeInTheDocument()
    await person.click(screen.getByRole('button', { name: 'Remove report.pdf' }))
    expect(screen.queryByTestId('m-upload')).toBeNull()
  })

  it('leaves a file the application keeps for its account as it is when its call is answered with that: no failure, no announcement, and the next file goes on', async () => {
    const { controls, person, port, drafts } = await open()
    await pick(person)
    const key = await started(controls)
    // The application lists the uploads of the account in force only, as native code does: the file
    // kept for another account is not among them.
    const real = port.uploadsOpen.bind(port)
    const listing = vi.spyOn(port, 'uploadsOpen').mockImplementation(async (mark) => (await real(mark)).filter((each) => each.key !== key))
    try {
      controls.pairedUploads.refuseRetaining(key, { code: 'PERMISSION_DENIED', message: words.KEPT_FOR_ITS_ACCOUNT })
      // Long enough for the answer to reach the page and, were it to say anything, to say it.
      await new Promise((resolve) => setTimeout(resolve, 100))
      expect(screen.queryByText(/was not sent/)).toBeNull()
      // The card on the composer is still the file being sent, not a failed one; the row says what the application said.
      expect(drafts.draft(SESSION).attachments.map((each) => [each.localId, each.upload])).toEqual([[key, 'uploading']])
      expect(line()).toBe(words.sentence(words.KEPT_FOR_ITS_ACCOUNT))
      await pick(person, 'second.pdf', 5)
      await started(controls, 2)
      expect(controls.pairedUploads.started.map((each) => each.name)).toEqual(['report.pdf', 'second.pdf'])
    } finally {
      listing.mockRestore()
    }
  })

  it('refuses a file over the hand-over bound by its name and size, and starts nothing', async () => {
    const { controls, person } = await open()
    const big = new File([new Uint8Array(1)], 'film.mov', { type: 'video/quicktime' })
    Object.defineProperty(big, 'size', { value: handedLimit('ios') + 1 })
    await person.upload(filesInput(), big)
    expect(
      await screen.findByText(
        'film.mov is 64.1 MB. This phone sends a picked file of at most 64 MB. Choose a smaller file.'
      )
    ).toBeInTheDocument()
    expect(controls.pairedUploads.started).toHaveLength(0)
  })

  it('refuses a file over an Android phone’s bound by its words, and sends the others as base64 text', async () => {
    const { controls, person, port } = await open(RIGHTS, 'android')
    const sent = vi.spyOn(port, 'attachmentUploadBytes')
    const big = new File([new Uint8Array(1)], 'film.mov', { type: 'video/quicktime' })
    Object.defineProperty(big, 'size', { value: handedLimit('android') + 1 })
    await person.upload(filesInput(), big)
    expect(await screen.findByText(/^film\.mov is [0-9.]+ MB\. This phone sends a picked file of at most [0-9]+ MB\./)).toBeInTheDocument()
    expect(controls.pairedUploads.started).toHaveLength(0)
    await pick(person, 'small.txt', 5)
    await started(controls)
    expect(sent.mock.calls[0]?.[0]).toMatchObject({ name: 'small.txt', byteLen: 5 })
    expect(sent.mock.calls[0]?.[0]).toHaveProperty('base64')
  })

  it('hands native code one file at a time: the next says it waits, and is read when its turn comes', async () => {
    const reading = vi.spyOn(File.prototype, 'arrayBuffer')
    try {
      const { controls, person } = await open()
      await person.upload(filesInput(), [
        new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }),
        new File([new Uint8Array(4)], 'two.pdf', { type: 'application/pdf' })
      ])
      const first = await started(controls)
      expect(lineOfFile('two.pdf').getByTestId('upload-line')).toHaveTextContent('Waiting: this phone sends one file at a time')
      expect(controls.pairedUploads.started).toHaveLength(1)
      expect(readNames(reading)).toEqual(['one.pdf'])
      act(() => {
        controls.pairedUploads.finish(first)
      })
      await started(controls, 2)
      expect(controls.pairedUploads.started[1]).toMatchObject({ name: 'two.pdf' })
      expect(readNames(reading)).toEqual(['one.pdf', 'two.pdf'])
    } finally {
      reading.mockRestore()
    }
  })

  it('shows a waiting file as being read when its own read begins, not as waiting for the one before it', async () => {
    let finishRead: () => void = () => undefined
    const slow = new Promise<ArrayBuffer>((resolve) => {
      finishRead = () => {
        resolve(new ArrayBuffer(4))
      }
    })
    const reading = vi
      .spyOn(File.prototype, 'arrayBuffer')
      .mockImplementation(function (this: File) {
        return this.name === 'two.pdf' ? slow : Promise.resolve(new ArrayBuffer(this.size))
      })
    try {
      const { controls, person } = await open()
      await person.upload(filesInput(), [
        new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }),
        new File([new Uint8Array(4)], 'two.pdf', { type: 'application/pdf' })
      ])
      const first = await started(controls)
      expect(lineOfFile('two.pdf').getByTestId('upload-line')).toHaveTextContent('Waiting: this phone sends one file at a time')
      act(() => {
        controls.pairedUploads.finish(first)
      })
      await waitFor(() => {
        expect(readNames(reading)).toEqual(['one.pdf', 'two.pdf'])
      })
      // The read of the second file has begun and has not ended: the file is being read.
      expect(lineOfFile('two.pdf').getByTestId('upload-line')).toHaveTextContent('Checking with the host')
      expect(controls.pairedUploads.started).toHaveLength(1)
      finishRead()
      await started(controls, 2)
    } finally {
      reading.mockRestore()
    }
  })

  it('does not read a file the person cancelled while it waited for the one before it', async () => {
    const reading = vi.spyOn(File.prototype, 'arrayBuffer')
    try {
      const { controls, person } = await open()
      await person.upload(filesInput(), [
        new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }),
        new File([new Uint8Array(4)], 'two.pdf', { type: 'application/pdf' })
      ])
      const first = await started(controls)
      await person.click(screen.getByRole('button', { name: 'Cancel sending two.pdf' }))
      await waitFor(() => {
        expect(lineOfFile('two.pdf').getByTestId('upload-line')).toHaveTextContent('Cancelled.')
      })
      act(() => {
        controls.pairedUploads.finish(first)
      })
      await new Promise((resolve) => setTimeout(resolve, 100))
      expect(controls.pairedUploads.started).toHaveLength(1)
      expect(readNames(reading)).toEqual(['one.pdf'])
    } finally {
      reading.mockRestore()
    }
  })

  it('hands one file at a time across the screens of the sessions: a file picked after the person left and came back waits', async () => {
    const reading = vi.spyOn(File.prototype, 'arrayBuffer')
    try {
      const { controls, person } = await open()
      await pick(person, 'one.pdf', 3)
      const first = await started(controls)
      // Leaving the session ends its screen and opening it makes a new one; the first file goes on.
      await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
      await openRow(person)
      await attachControl()
      await pick(person, 'two.pdf', 4)
      await screen.findByText('two.pdf')
      expect(readNames(reading)).toEqual(['one.pdf'])
      expect(lineOfFile('two.pdf').getByTestId('upload-line')).toHaveTextContent('Waiting: this phone sends one file at a time')
      expect(controls.pairedUploads.started).toHaveLength(1)
      act(() => {
        controls.pairedUploads.finish(first)
      })
      await started(controls, 2)
      expect(controls.pairedUploads.started[1]).toMatchObject({ name: 'two.pdf' })
      expect(readNames(reading)).toEqual(['one.pdf', 'two.pdf'])
    } finally {
      reading.mockRestore()
    }
  })

  /**
   * Makes the session lookup fail once `binds` files have been added to the draft: the lookups the
   * screen and those files made before are not touched, so what fails is a later file's own turn.
   */
  const refuseTheSessionLookupAfter = (
    { port, controls }: Pick<Awaited<ReturnType<typeof open>>, 'port' | 'controls'>,
    binds: number
  ) => {
    const read = port.sessionRead.bind(port)
    vi.spyOn(port, 'sessionRead').mockImplementation((params) =>
      controls.pairedUploads.binds.length >= binds ? Promise.reject(new Error('the session could not be read')) : read(params)
    )
  }

  it('ends a queued file in its failure when its session cannot be read, with Remove, and starts nothing for it', async () => {
    const opened = await open()
    const { controls, person } = opened
    refuseTheSessionLookupAfter(opened, 1)
    await person.upload(filesInput(), [
      new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }),
      new File([new Uint8Array(4)], 'two.pdf', { type: 'application/pdf' })
    ])
    const first = await started(controls)
    expect(lineOfFile('two.pdf').getByTestId('upload-line')).toHaveTextContent('Waiting: this phone sends one file at a time')
    // The first file's own lookups are made; the second file's is refused.
    act(() => {
      controls.pairedUploads.finish(first)
    })
    await waitFor(() => {
      expect(lineOfFile('two.pdf').getByTestId('upload-line')).toHaveTextContent('The session could not be read')
    })
    expect(lineOfFile('two.pdf').getByRole('button', { name: 'Remove two.pdf' })).toBeInTheDocument()
    expect(controls.pairedUploads.started).toHaveLength(1)
  })

  it('ends a first file in its failure, not as cancelled, when its session cannot be read', async () => {
    const opened = await open()
    const { controls, person } = opened
    refuseTheSessionLookupAfter(opened, 0)
    await pick(person, 'one.pdf', 3)
    await waitFor(() => {
      expect(line()).toBe('The session could not be read')
    })
    expect(line()).not.toMatch(/Cancelled/)
    expect(screen.getByRole('button', { name: 'Remove one.pdf' })).toBeInTheDocument()
    expect(controls.pairedUploads.started).toHaveLength(0)
  })

  it('says a photo the web view cannot read could not be read, and does not call it cancelled', async () => {
    const { controls, person } = await open()
    const reading = vi.spyOn(File.prototype, 'arrayBuffer').mockRejectedValue(new Error('EFAULT'))
    try {
      await pick(person, 'photo.jpg')
      await waitFor(() => {
        expect(line()).toBe(UNREADABLE_WORDS)
      })
      expect(line()).not.toMatch(/Cancelled/)
      expect(controls.pairedUploads.started).toHaveLength(0)
      await person.click(screen.getByRole('button', { name: 'Remove photo.jpg' }))
      expect(screen.queryByTestId('m-upload')).toBeNull()
    } finally {
      reading.mockRestore()
    }
  })

  it('keeps the finished upload when the draft refuses it, and adds it again on request', async () => {
    const { controls, person } = await open()
    controls.pairedUploads.refuseNextBind({ code: 'PERMISSION_DENIED', message: words.DRAFT_GONE })
    await pick(person)
    const key = await started(controls)
    act(() => {
      controls.pairedUploads.finish(key)
    })
    await waitFor(() => {
      expect(line()).toBe(
        `Sent in full and kept by the host. It was not added to this draft: ${words.sentence(words.DRAFT_GONE)}`
      )
    })
    await person.click(screen.getByRole('button', { name: 'Add again' }))
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    expect(controls.pairedUploads.binds).toHaveLength(2)
  })

  it('shows a file the application kept across a restart on its own session, and adds a published one', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS })
    const handle = {
      transfer_id: '99999999-9999-4999-8999-000000000777',
      environment_id: 'e',
      byte_len: '9',
      content_digest: 'c'.repeat(64),
      declared_media_type: 'application/octet-stream',
      original_file_name: 'kept.bin',
      presented_as_image: false,
      session_id: null,
      preview: null,
      published_at_ms: '1',
      expires_at_ms: '2',
      submitted: false
    }
    const entry = (key: string, state: 'published' | 'cannotResume' | 'waiting', sessionId: string | null, said: string | null) => ({
      key,
      state,
      sessionId,
      fileName: `${key}.bin`,
      byteLen: 9,
      acknowledgedChunks: 0,
      chunks: 0,
      stage: null,
      handle: state === 'published' ? handle : null,
      said
    })
    controls.pairedUploads.leave([
      entry('published-1', 'published', SESSION, null),
      entry('stuck-1', 'cannotResume', SESSION, words.CANNOT_RESUME),
      entry('other-1', 'waiting', '8a7b6c50-22bb-4c3d-8e4f-000000000102', null)
    ])
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await screen.findByTestId('draft-attachments')
    expect(screen.getAllByTestId('m-upload')).toHaveLength(2)
    expect(lineOfFile('published-1.bin').getByTestId('upload-line')).toHaveTextContent(
      'Sent in full and kept by the host. Not added to a draft yet'
    )
    expect(lineOfFile('stuck-1.bin').getByTestId('upload-line')).toHaveTextContent(
      words.sentence(words.CANNOT_RESUME)
    )
    expect(screen.queryByText(technicalWordText('other-1.bin'))).toBeNull()
    await person.click(within(lineOfFile('published-1.bin').getByTestId('upload-line').parentElement as HTMLElement).getByRole('button', { name: 'Add to draft' }))
    await waitFor(() => {
      expect(controls.pairedUploads.binds).toHaveLength(1)
    })
    await waitFor(() => {
      expect(lineOfFile('published-1.bin').getByTestId('upload-line')).toHaveTextContent('Added to this draft')
    })
  })
})

describe('the attach sheet while the system picker is open', () => {
  it('stays open with its file field in the page at the press of a choice, and the picked file arrives', async () => {
    const { controls, person } = await open()
    const field = filesInput()
    const sheet = () => screen.getByRole('dialog', { name: 'Attach a photo or file' })
    expect(sheet()).toHaveAttribute('data-open', 'true')
    // A press on a choice hands the page to the system's picker: the sheet that holds the field stays.
    await person.click(screen.getByRole('button', { name: 'Files' }))
    expect(screen.queryByRole('dialog', { name: 'Attach a photo or file' })?.getAttribute('data-open') ?? 'gone').toBe('true')
    expect(field.isConnected).toBe(true)
    // The pick returns with a file: it arrives, and the sheet closes after it.
    await person.upload(field, new File([new Uint8Array(12)], 'report.pdf', { type: 'application/pdf' }))
    await started(controls)
    expect(controls.pairedUploads.started[0]).toMatchObject({ name: 'report.pdf', byteLen: 12 })
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Attach a photo or file' })).toBeNull()
    })
  })
})

describe('the draft the application keeps across a restart', () => {
  const handleOf = (id: string) => ({
    transfer_id: id,
    environment_id: 'e',
    byte_len: '9',
    content_digest: 'c'.repeat(64),
    declared_media_type: 'application/pdf',
    original_file_name: `${id}.pdf`,
    presented_as_image: false,
    session_id: null,
    preview: null,
    published_at_ms: '1',
    expires_at_ms: '2',
    submitted: false
  })

  describe('the controls on a retained upload', () => {
    const kept = { kind: 'kept', words: words.REMOVE_FIRST } as const
    function button(phase: Phase, recovering: boolean) {
      const add = vi.fn()
      const remove = vi.fn()
      const handle = handleOf('kept')
      const row = {
        key: 'kept', sessionId: SESSION, name: handle.original_file_name, byteLen: 9, handle, note: null, awaited: false
      }
      const show = (next: Phase, interrupted: boolean) => (
        <UploadRowView
          row={{ ...row, phase: next }}
          attachment={null}
          actions={{ add, remove, cancel: vi.fn() }}
          removal={{ target: 'kept', owner: () => SESSION }}
          target={44}
          recovering={interrupted}
          unconfirmed={interrupted}
          others={1}
        />
      )
      const view = render(show(phase, recovering))
      return { add, remove, change: (next: Phase, interrupted: boolean) => view.rerender(show(next, interrupted)) }
    }

    it('requires the interrupted draft refusal before it offers recovery', () => {
      expect(needsDraftClear({ kind: 'kept', words: 'not connected' })).toBe(false)
      expect(needsDraftClear(kept)).toBe(true)
    })

    it('offers ordinary Remove for a confirmed file outside recovery', () => {
      button({ kind: 'bound' }, false)
      expect(screen.queryByText('Clear draft files')).toBeNull()
      expect(screen.getByRole('button', { name: 'Remove kept.pdf and the other files kept with this draft' })).toBeEnabled()
    })

    it('says what Clear removes and requests that action alone', () => {
      const { remove, add } = button({ kind: 'bound' }, true)
      const clear = screen.getByRole('button', { name: 'Clear draft files, including kept.pdf' })
      expect(clear).toHaveAccessibleDescription('Clears all files from this draft.')
      fireEvent.click(clear)
      expect(remove).toHaveBeenCalledTimes(1)
      expect(add).not.toHaveBeenCalled()
    })

    it('offers Hide for the published file without adding it', () => {
      const { remove, add } = button(kept, true)
      fireEvent.click(screen.getByRole('button', { name: 'Hide this file, kept.pdf' }))
      expect(remove).toHaveBeenCalledTimes(1)
      expect(add).not.toHaveBeenCalled()
    })

    it('withdraws Clear advice as soon as recovery ends', () => {
      const { change } = button(kept, true)
      expect(line()).toBe(words.REMOVE_FIRST)
      change(kept, false)
      expect(line()).not.toContain('Clear draft files')
      expect(screen.getByRole('button', { name: 'Add again' })).toBeEnabled()
    })

    it('keeps focus on Add again across a retry and a refusal', () => {
      const { change } = button(kept, true)
      const add = screen.getByRole('button', { name: 'Add again' })
      add.focus()
      change({ kind: 'retrying' }, true)
      expect(add).toHaveFocus()
      expect(add).toHaveAttribute('aria-busy', 'true')
      expect(add).toHaveAttribute('aria-disabled', 'true')
      change(kept, true)
      expect(add).toHaveFocus()
    })

    it('ignores repeated Add again during a retry', () => {
      const { add } = button({ kind: 'retrying' }, true)
      fireEvent.click(screen.getByRole('button', { name: 'Add again' }))
      expect(add).not.toHaveBeenCalled()
    })

    it('keeps Hide disabled while Add again waits', () => {
      const { remove } = button({ kind: 'retrying' }, true)
      const hide = screen.getByRole('button', { name: 'Hide this file, kept.pdf' })
      expect(hide).toBeDisabled()
      fireEvent.click(hide)
      expect(remove).not.toHaveBeenCalled()
    })
  })

  const shownDraft = async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS })
    const host = controls.pairedUploads
    const first = handleOf('shown')
    const other = handleOf('second')
    host.keep(SESSION, first)
    host.keep(SESSION, other)
    const view = await mountPhone(port, 'ios')
    await waitFor(() => {
      expect(screen.getAllByText('Added to this draft')).toHaveLength(2)
    })
    return { ...view, host, first, other, port, controls }
  }

  // Read one existing file on a fresh screen. No upload or bind takes place.
  for (const state of ['confirmed', 'null', 'omitted', 'refused', 'cached refusal'] as const) {
    it('requires a confirmed revision before Send and Queue on open: ' + state, async () => {
      const { port, controls } = fakeHost()
      controls.reachAsPhone({ rights: RIGHTS })
      const host = controls.pairedUploads
      const text = 'Check this file'
      const file = {
        ...handleOf('review'), environment_id: (await port.connectionState()).environment_id!,
        transfer_id: 'af42bd2c-58a9-472e-86ae-71defbd970aa', session_id: SESSION, expires_at_ms: '4102444800000'
      }
      host.keep(SESSION, file)
      await port.deviceDraftSave({
        id: null, expectedRevision: null, sessionId: SESSION,
        applicationInstanceId: null, agentBindingRevision: null, state: 'open', text, attachments: [file]
      })
      const refusal = 'this device keeps a draft for this session that this release cannot read: another release wrote it, or it is damaged'
      const refused = receivedFailure({ code: 'PERMISSION_DENIED', message: refusal, user_action: 'none', retry: 'no_retry' })
      const read = port.draftCreate.bind(port)
      let reopened = false
      let reject = state === 'refused'
      const calls = vi.spyOn(port, 'draftCreate').mockImplementation(async (...args) => {
        if (reject) return Promise.reject(refused)
        const reply = await read(...args)
        if (reopened || (state !== 'omitted' && state !== 'null')) return reply
        const { made, draftId, attachments, discardPending, discardUnknown, submittedActionId, submittedLocalId } = host.kept(SESSION)
        return { ...reply, value: { made, draftId, attachments, discardPending, discardUnknown, submittedActionId, submittedLocalId, ...(state === 'null' ? { revision: null } : {}) } }
      })
      const edit = vi.spyOn(port, 'draftSetText')
      const end = vi.spyOn(port, 'draftEnd')
      const { person, drafts, uploads } = await mountPhone(port, 'ios')
      const field = () => screen.getByRole('textbox', { name: 'Message this session' })
      const send = () => screen.getByRole('button', { name: /^Send$/ })
      const remove = () => screen.getByRole('button', { name: /^Remove review[.]pdf/ })
      const confirmed = async () => {
        await waitFor(() => {
          expect(uploads.ready(SESSION)).toBe(true)
          expect(send()).toBeEnabled()
          expect(remove()).toBeEnabled()
          expect(line()).toBe('Added to this draft')
          expect(screen.getByTestId('m-upload')).toHaveAttribute('data-tone', 'done')
          expect(field()).toHaveValue(text)
        })
      }
      if (state === 'cached refusal') {
        await confirmed()
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        reject = true
        calls.mockClear()
        await openRow(person)
      }
      await waitFor(() => {
        expect(calls).toHaveBeenCalled()
        expect(field()).toHaveValue(text)
      })
      if (state === 'confirmed') {
        await confirmed()
        expect(await reach(person, 'Queue')).toBeEnabled()
        await person.keyboard('{Escape}')
      } else {
        const why = state === 'null' ? /Reopen the session or choose Remove from phone/ : /Reopen this session to check the draft files/
        await waitFor(() => expect(send()).toHaveAccessibleDescription(why))
        expect(field()).toHaveAccessibleDescription(why)
        expect(send()).toBeDisabled()
        if (state === 'null' || state === 'cached refusal') {
          expect(line()).toBe('Draft status unknown')
          expect(screen.getByTestId('m-upload')).toHaveAttribute('data-tone', 'warning')
        }
        if (state === 'null') {
          const clear = screen.getByRole('button', { name: 'Clear draft files, including review.pdf' })
          expect(clear).toBeEnabled()
          expect(clear).toHaveAccessibleDescription('Clears all files from this draft.')
        } else {
          expect(remove()).toBeDisabled()
          expect(remove()).toHaveAccessibleDescription(why)
          await person.click(remove())
          expect(controls.drafts.all()[0]?.attachments).toHaveLength(1)
        }
        const queue = await reach(person, 'Queue')
        expect(queue).toBeDisabled()
        expect(queue).toHaveAccessibleDescription(why)
        await person.keyboard('{Escape}')
        expect(edit).not.toHaveBeenCalled()
        expect(end).not.toHaveBeenCalled()
        reopened = true
        reject = false
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        await openRow(person)
        await confirmed()
      }
      await drafts.settled()
      expect(controls.promptParams).toEqual([])
      expect(controls.queuedParams).toEqual([])
      expect(host.texts).toEqual([])
      expect(end).not.toHaveBeenCalled()
      expect(host.kept(SESSION).attachments).toEqual([{ handle: file }])
      expect(controls.drafts.all()).toMatchObject([{ text }])
    })
  }

  describe('a pending Clear', () => {
    const check = () => screen.getByRole('button', { name: 'Check draft files' })
    const field = () => screen.getByRole('textbox', { name: 'Message this session' })
    const send = () => screen.getByRole('button', { name: 'Send' })
    const review = () => screen.findByRole('dialog', { name: 'Review draft files' })
    const clear = (dialog: HTMLElement) => within(dialog).getByRole('button', { name: 'Clear draft files' })
    const unknown = receivedFailure({
      code: 'OUTCOME_UNKNOWN', retry: 'outcome_unknown', user_action: 'none', message: 'private failure'
    })

    async function start(empty = false, previous = false) {
      const { port, controls } = fakeHost()
      controls.reachAsPhone({ rights: RIGHTS })
      const host = controls.pairedUploads
      const handles = [handleOf('first'), handleOf('second')]
      for (const handle of handles) host.keep(SESSION, handle)
      const original = host.kept(SESSION)
      if (!original.draftId) throw new Error('Missing draft')
      if (empty) original.attachments.length = 0
      const state = { ...original, discardPending: true, discardUnknown: previous }
      vi.spyOn(host, 'kept').mockImplementation(() => ({ ...state }))
      const end = vi.spyOn(port, 'draftEnd')
      const read = vi.spyOn(port, 'draftRead')
      const view = await mountPhone(port, 'ios')
      await waitFor(() => expect(check()).toBeEnabled())
      const list = {
        draftId: original.draftId, revision: '1',
        attachments: empty ? [] : handles.map((handle) => ({ handle }))
      }
      const release = (changed: boolean) => {
        state.discardPending = false
        state.discardUnknown = true
        if (changed) state.revision = null
      }
      return { ...view, controls, port, host, state, end, read, release, list }
    }

    for (const revision of ['2', '4']) {
      const title = revision === '2'
        ? 'rejects revision 2 after a lost refusal leaves revision 3 on the device'
        : 'reviews revision 4 after a lost refusal leaves revision 3 on the device'
      it(title, async () => {
        const { port, controls } = fakeHost()
        controls.reachAsPhone({ rights: RIGHTS })
        const host = controls.pairedUploads
        const files = [handleOf('first'), handleOf('second')]
        for (const file of files) host.keep(SESSION, file)
        const original = host.kept(SESSION)
        const { draftId } = original
        if (!draftId) throw new Error('Missing device draft')
        const expected = { draftId, revision: '3', transferIds: ['first', 'second'] }
        // The host refused Clear after another edit. Only a checked read resolves that lost answer.
        let pending = true
        const kept = host.kept.bind(host)
        vi.spyOn(host, 'kept').mockImplementation(id => {
          const saved = kept(id)
          return saved.made ? { ...saved, revision: '3', discardPending: pending } : saved
        })
        const read = vi.spyOn(port, 'draftRead').mockImplementation(async () => {
          pending = false
          return { draftId, revision, attachments: files.map(handle => ({ handle })) }
        })
        const end = vi.spyOn(port, 'draftEnd').mockImplementation(async () => { host.sent(SESSION) })
        const { person, drafts } = await mountPhone(port, 'ios')
        await person.type(field(), 'keep this note')
        await drafts.settled()
        const opening = controls.standings.tokenOf(SESSION)
        const unchanged = { ...original, revision: '3', discardPending: false }
        const inspect = async (count: number) => {
          await waitFor(() => expect(check()).toBeEnabled())
          expect(send()).toBeDisabled()
          expect(end).not.toHaveBeenCalled()
          await person.click(check())
          await waitFor(() => expect(read).toHaveBeenCalledTimes(count))
          expect(read.mock.calls[count - 1]?.[2]).toEqual({ opening, expected })
          expect(host.kept(SESSION)).toEqual(unchanged)
          const dialog = await screen.findByRole('dialog', { name: 'Review draft files' }, { timeout: 2500 })
          expect(dialog).toHaveTextContent('first.pdf')
          expect(dialog).toHaveTextContent('second.pdf')
          expect(end).not.toHaveBeenCalled()
          return dialog
        }
        expect(read).not.toHaveBeenCalled()
        if (revision === '2') {
          await waitFor(() => expect(check()).toBeEnabled())
          await person.click(check())
          await screen.findByText('Could not confirm Clear. Check again later.', {}, { timeout: 2500 })
          expect(read).toHaveBeenCalledTimes(1)
          expect(read.mock.calls[0]?.[2]).toEqual({ opening, expected })
          expect(host.kept(SESSION)).toEqual(unchanged)
          expect(send()).toBeDisabled()
          expect(field()).toHaveValue('keep this note')
          expect(screen.queryByRole('dialog')).toBeNull()
          expect(end).not.toHaveBeenCalled()
          return
        }
        const first = await inspect(1)
        await person.click(within(first).getByRole('button', { name: 'Back to draft' }))
        await waitFor(() => expect(first).not.toBeInTheDocument())
        expect(field()).toHaveValue('keep this note')
        expect(host.kept(SESSION)).toEqual(unchanged)
        expect(screen.getAllByTestId('m-upload')).toHaveLength(2)
        expect(read).toHaveBeenCalledTimes(1)
        const next = await inspect(2)
        await waitFor(() => expect(clear(next)).toBeEnabled())
        await person.click(clear(next))
        await waitFor(() => expect(next).not.toBeInTheDocument())
        expect(end).toHaveBeenCalledTimes(1)
        expect(end.mock.calls[0]?.[2]).toEqual({ opening, expected: { ...expected, revision: '4' } })
        expect(host.kept(SESSION).made).toBe(false)
        expect(screen.queryByTestId('m-upload')).toBeNull()
        expect(field()).toHaveValue('keep this note')
        expect(controls.submissions).toBe(0)
      })
    }

    for (const empty of [false, true]) {
      it(`checks only on a press and restores a verified unchanged ${empty ? 'empty' : 'nonempty'} draft`, async () => {
        const { controls, person, read, end, state, list, release, drafts, uploads } = await start(empty)
        await person.type(field(), 'keep this note')
        await drafts.settled()
        expect(send()).toBeDisabled()
        expect(await attachControl()).toBeDisabled()
        expect(screen.queryByRole('button', { name: /^Remove \S+[.]pdf|^Clear draft/ })).toBeNull()
        // A pending Clear leaves the way off the phone open: it waits for no host answer.
        expect(screen.getByRole('button', { name: 'Remove from phone' })).toBeEnabled()
        expect(await reach(person, 'Queue')).toBeDisabled()
        await person.keyboard('{Escape}')
        await act(async () => { await uploads.reconcile(SESSION) })
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        await openRow(person)
        await waitFor(() => expect(check()).toBeEnabled())
        expect(read).not.toHaveBeenCalled()
        expect(end).not.toHaveBeenCalled()
        expect(field()).toHaveValue('keep this note')
        const opening = controls.standings.tokenOf(SESSION)
        read.mockRejectedValueOnce(unknown)
        await person.click(check())
        expect(await screen.findByText('Could not confirm Clear. Check again later.')).toBeVisible()
        expect(read.mock.calls[0]?.[2]).toEqual({ opening, expected: {
          draftId: state.draftId, revision: state.revision, transferIds: empty ? [] : ['first', 'second']
        } })
        expect(check()).toBeEnabled()
        expect(send()).toBeDisabled()
        await person.type(field(), ' again')
        read.mockImplementationOnce(async () => { release(false); return list })
        await person.click(check())
        await waitFor(() => expect(send()).toBeEnabled())
        expect(screen.getByText('An earlier Clear is unconfirmed.')).toBeVisible()
        expect(screen.queryByRole('button', { name: 'Check draft files' })).toBeNull()
        expect(screen.queryByRole('dialog')).toBeNull()
        expect(read).toHaveBeenCalledTimes(2)
        expect(end).not.toHaveBeenCalled()
        expect(controls.submissions).toBe(0)
        expect(field()).toHaveValue('keep this note again')
      })
    }

    it('reads the saved flags after a lost Clear without repeating the discard or checking the host', async () => {
      const { port, person, host, uploads } = await shownDraft()
      const kept = host.kept.bind(host)
      vi.spyOn(host, 'kept').mockImplementation((id) => ({ ...kept(id), discardPending: true }))
      const read = vi.spyOn(port, 'draftRead')
      const end = vi.spyOn(port, 'draftEnd').mockRejectedValue(unknown)
      const saved = vi.spyOn(port, 'draftCreate')
      await person.type(field(), 'hold it')
      await person.click(screen.getByRole('button', { name: /^Remove shown/ }))
      await waitFor(() => expect(check()).toBeEnabled())
      expect(saved).toHaveBeenCalledTimes(1)
      expect(screen.getByText('Clear is pending.')).toBeVisible()
      await act(async () => { await uploads.reconcile(SESSION) })
      expect(field()).toHaveValue('hold it')
      expect(read).not.toHaveBeenCalled()
      expect(end).toHaveBeenCalledTimes(1)
    })

    for (const change of ['add', 'order', 'revision'] as const) {
      it(`keeps checked files separate from the draft after a change of ${change}`, async () => {
        const { person, controls, end, read, list, release, state } = await start(false, true)
        const selected = change === 'add' ? [...list.attachments, { handle: handleOf('third') }] :
          change === 'order' ? [...list.attachments].reverse() : list.attachments
        const current = { ...list, revision: '9007199254740995', attachments: selected }
        read.mockImplementationOnce(async () => { release(true); return current })
        await person.type(field(), 'keep my note')
        expect(screen.getByText('Clear is pending. An earlier Clear is unconfirmed.')).toBeVisible()
        await person.click(check())
        const dialog = await review()
        const listView = within(dialog).getByRole('list', { name: 'Files on this draft' })
        expect(Array.from(listView.querySelectorAll('bdi'), (el) => el.textContent))
          .toEqual(selected.map((item) => item.handle.original_file_name))
        expect(end).not.toHaveBeenCalled()
        await person.click(within(dialog).getByRole('button', { name: 'Back to draft' }))
        await waitFor(() => expect(dialog).not.toBeInTheDocument())
        expect(screen.getByText('An earlier Clear is unconfirmed.')).toBeVisible()
        expect(send()).toBeDisabled()
        expect(screen.getAllByTestId('m-upload')).toHaveLength(2)
        expect(end).not.toHaveBeenCalled()
        read.mockResolvedValueOnce(current)
        await person.click(check())
        const second = await review()
        await waitFor(() => expect(clear(second)).toBeEnabled())
        expect(read.mock.calls[1]?.[2].expected).toEqual({
          draftId: state.draftId, revision: null, transferIds: ['first', 'second']
        })
        end.mockResolvedValueOnce()
        await person.click(clear(second))
        await waitFor(() => expect(second).not.toBeInTheDocument())
        expect(end).toHaveBeenCalledTimes(1)
        expect(end.mock.calls[0]?.[2]).toEqual({ opening: controls.standings.tokenOf(SESSION), expected: {
          draftId: list.draftId, revision: current.revision, transferIds: selected.map((item) => item.handle.transfer_id)
        } })
        expect(field()).toHaveValue('keep my note')
        expect(screen.queryByText('An earlier Clear is unconfirmed.')).toBeNull()
        expect(screen.queryByTestId('m-upload')).toBeNull()
        expect(controls.submissions).toBe(0)
      })
    }

    for (const cause of ['pending', 'missing', 'order', 'save', 'counterfeit'] as const) {
      it(`keeps the block when a confirmation is unverifiable after ${cause}`, async () => {
        const { person, port, read, end, list, state } = await start()
        const third = handleOf('unverified')
        await person.type(field(), 'preserve')
        read.mockImplementationOnce(async () => {
          if (cause === 'missing') state.draftId = null
          if (cause === 'order') state.attachments = [...state.attachments].reverse()
          if (cause === 'save') vi.spyOn(port, 'draftCreate').mockRejectedValueOnce(new Error('save'))
          if (cause === 'counterfeit') state.discardPending = false
          return { ...list, attachments: [...list.attachments, { handle: third }] }
        })
        await person.click(check())
        await screen.findByText('Could not confirm Clear. Check again later.')
        expect(send()).toBeDisabled()
        expect(field()).toHaveValue('preserve')
        expect(screen.queryByRole('dialog')).toBeNull()
        expect(document.body).not.toHaveTextContent(third.original_file_name)
        expect(end).not.toHaveBeenCalled()
      })
    }

    it('recognises the original applied result after checking an empty draft', async () => {
      const { person, read, end } = await start(true)
      await person.type(field(), 'not submitted')
      read.mockResolvedValueOnce(null)
      await person.click(check())
      await waitFor(() => expect(send()).toBeEnabled())
      expect(screen.queryByRole('button', { name: 'Check draft files' })).toBeNull()
      expect(end).not.toHaveBeenCalled()
      expect(field()).toHaveValue('not submitted')
    })

    it('withdraws the sheet when the local file order changes before confirmation', async () => {
      const { person, read, end, state, list, release, uploads } = await start()
      read.mockImplementationOnce(async () => { release(true); return { ...list, revision: '2' } })
      await person.click(check())
      const dialog = await review()
      const button = clear(dialog)
      await waitFor(() => expect(button).toBeEnabled())
      state.attachments = [...state.attachments].reverse()
      await act(async () => { await uploads.reconcile(SESSION) })
      await waitFor(() => expect(dialog).not.toBeInTheDocument())
      fireEvent.click(button)
      expect(end).not.toHaveBeenCalled()
    })

    it('drops a review returned after this session reopens', async () => {
      const { person, read, end, list } = await start()
      let resume = () => {}
      const pending = new Promise<void>((resolve) => { resume = resolve })
      read.mockImplementationOnce(async () => { await pending; return { ...list, revision: '2' } })
      await person.click(check())
      await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
      await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
      await openRow(person)
      await act(async () => { resume(); await pending })
      await waitFor(() => expect(check()).toBeEnabled())
      expect(end).not.toHaveBeenCalled()
      expect(screen.queryByRole('dialog')).toBeNull()
    })
  })

  describe('checked removal on a paired host', () => {
    const conflict = receivedFailure({
      code: 'DRAFT_CONFLICT', message: 'the draft changed', retry: 'no_retry', user_action: 'none'
    })
    const review = () => screen.findByRole('dialog', { name: 'Review draft files' })
    const clear = (dialog: HTMLElement) => within(dialog).getByRole('button', { name: 'Clear draft files' })
    const names = (dialog: HTMLElement) => Array.from(
      within(dialog).getByRole('list', { name: 'Files on this draft' }).querySelectorAll('bdi'), (n) => n.textContent
    )
    async function changed() {
      const f = await shownDraft()
      const original = f.host.kept(SESSION)
      if (original.draftId === null) throw new Error('missing draft')
      const opening = f.controls.standings.tokenOf(SESSION)
      const expected = { draftId: original.draftId, revision: original.revision, transferIds: ['shown', 'second'] }
      const actual = {
        draftId: original.draftId, revision: '9007199254740995',
        attachments: ['shown', 'second', 'new'].map((id) => ({ handle: handleOf(id) }))
      }
      const end = vi.spyOn(f.port, 'draftEnd').mockRejectedValueOnce(conflict)
      const read = vi.spyOn(f.port, 'draftRead').mockResolvedValue(actual)
      const remove = () => f.person.click(screen.getByRole('button', { name: /^Remove shown[.]pdf/ }))
      return { ...f, opening, expected, actual, original, end, read, remove }
    }

    it('shows all host files in order and requires a separate press under the same opening', async () => {
      const { host, person, controls, opening, expected, actual, original, end, read, remove, drafts } = await changed()
      const field = screen.getByRole('textbox', { name: 'Message this session' })
      await person.type(field, 'keep this note')
      await drafts.settled()
      await remove()
      const dialog = await review()
      expect(names(dialog)).toEqual(['shown.pdf', 'second.pdf', 'new.pdf'])
      expect(within(dialog).getByRole('button', { name: 'Back to draft' })).toHaveFocus()
      expect(end).toHaveBeenCalledTimes(1)
      expect(read).toHaveBeenCalledTimes(1)
      expect(read.mock.calls[0]?.[2]).toEqual({ expected, opening })
      expect(end.mock.calls[0]?.[2]).toEqual({ expected, opening })
      expect(read.mock.calls[0]?.[3]).toBe(end.mock.calls[0]?.[3])
      expect(host.kept(SESSION)).toEqual(original)
      expect(drafts.draft(SESSION).attachments.map((a) => a.transferId)).toEqual(expected.transferIds)
      expect(controls.promptParams).toEqual([])
      expect(controls.queuedParams).toEqual([])
      const accept = clear(dialog)
      await waitFor(() => expect(accept).toBeEnabled())
      expect(end).toHaveBeenCalledTimes(1)
      end.mockImplementationOnce(async () => { host.sent(SESSION) })
      await person.click(accept)
      await waitFor(() => expect(dialog).not.toBeInTheDocument())
      expect(end).toHaveBeenCalledTimes(2)
      expect(end.mock.calls[1]?.[2]).toEqual({ opening, expected: {
        draftId: actual.draftId, revision: actual.revision, transferIds: ['shown', 'second', 'new']
      } })
      expect(screen.queryByTestId('m-upload')).toBeNull()
      expect(field).toHaveValue('keep this note')
    })

    it('replaces a conflicting review without clearing again until another decision', async () => {
      const { host, person, actual, original, end, read, remove } = await changed()
      await remove()
      const first = await review()
      const button = clear(first)
      await waitFor(() => expect(button).toBeEnabled())
      end.mockRejectedValueOnce(conflict)
      read.mockResolvedValueOnce({ ...actual, revision: '9007199254740996', attachments: [...actual.attachments].reverse() })
      await person.click(button)
      // Both lists contain the same names. Wait for the first sheet to give up focus.
      await waitFor(() => expect(first).not.toBeInTheDocument())
      const next = await review()
      expect(within(next).getByRole('button', { name: 'Back to draft' })).toHaveFocus()
      expect(within(next).getByText('new.pdf')).toBeInTheDocument()
      await waitFor(() => expect(names(next)).toEqual(['new.pdf', 'second.pdf', 'shown.pdf']))
      expect(read.mock.calls[1]?.[2]).toEqual(end.mock.calls[1]?.[2])
      expect(end).toHaveBeenCalledTimes(2)
      await person.click(within(next).getByRole('button', { name: 'Back to draft' }))
      await waitFor(() => expect(next).not.toBeInTheDocument())
      expect(host.kept(SESSION)).toEqual(original)
      expect(end).toHaveBeenCalledTimes(2)
    })

    for (const why of ['unsupported', 'lost Clear answer', 'read refused', 'wrong draft', 'duplicate', 'unconfirmed'] as const) {
      it(`keeps the saved list and withholds unverified names on ${why}`, async () => {
        const { host, actual, original, end, read, remove } = await changed()
        const hidden = { handle: handleOf('private-host-file') }
        const noRead = why === 'unsupported' || why === 'lost Clear answer'
        if (noRead) {
          end.mockReset().mockRejectedValueOnce(receivedFailure({
            code: why === 'unsupported' ? 'RESOURCE_UNAVAILABLE' : 'DRAFT_CONFLICT',
            message: why === 'unsupported' ? words.UPDATE_THE_HOST_TO_END_A_DRAFT : 'lost answer', user_action: 'none',
            retry: why === 'unsupported' ? 'no_retry' : 'outcome_unknown'
          }))
        } else if (why === 'read refused') {
          read.mockRejectedValueOnce(new Error('private-host-file.pdf'))
        } else {
          read.mockResolvedValueOnce({
            draftId: why === 'wrong draft' ? 'other' : actual.draftId,
            revision: why === 'unconfirmed' ? '' : '8',
            attachments: why === 'duplicate' ? [hidden, hidden] : [hidden]
          })
        }
        await remove()
        const notice = why === 'unsupported' ? words.UPDATE_THE_HOST_TO_END_A_DRAFT
          : why === 'lost Clear answer' ? /lost answer/i : 'Could not check the draft files.'
        expect(await screen.findByText(notice)).toBeInTheDocument()
        expect(screen.queryByRole('dialog', { name: 'Review draft files' })).toBeNull()
        expect(document.body).not.toHaveTextContent('private-host-file')
        expect(end).toHaveBeenCalledTimes(1)
        expect(read).toHaveBeenCalledTimes(noRead ? 0 : 1)
        expect(host.kept(SESSION)).toEqual(original)
      })
    }

    it('recognises a retained applied Clear without issuing another discard', async () => {
      const { host, end, read, remove } = await changed()
      read.mockImplementationOnce(async () => { host.sent(SESSION); return null })
      await remove()
      await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
      expect(screen.queryByRole('dialog', { name: 'Review draft files' })).toBeNull()
      expect(end).toHaveBeenCalledTimes(1)
      expect(read).toHaveBeenCalledTimes(1)
    })

    for (const change of ['opening', 'rights', 'account'] as const) {
      it(`withholds the read when the ${change} changes`, async () => {
        const { person, controls, actual, read, end, remove } = await changed()
        let resume = () => {}
        const held = new Promise<void>((resolve) => { resume = resolve })
        read.mockImplementationOnce(async () => { await held; return actual })
        await remove()
        await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
        if (change === 'opening') {
          await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
          await openRow(person)
        } else {
          act(() => {
            if (change === 'rights') controls.setRights(['session.view'])
            else controls.account.set(signedIn('other'))
          })
        }
        await act(async () => { resume(); await held })
        expect(end).toHaveBeenCalledTimes(1)
        expect(screen.queryByRole('dialog', { name: 'Review draft files' })).toBeNull()
        expect(document.body).not.toHaveTextContent('new.pdf')
      })
    }

    for (const action of ['Send', 'Queue'] as const) {
      it(`checks a host-only revision conflict explicitly after ${action} and reopen`, async () => {
        const { person, host, port, controls, drafts, first, other } = await shownDraft()
        const original = host.kept(SESSION)
        const draftId = original.draftId!
        const expected = { draftId, revision: null, transferIds: ['shown', 'second'] }
        const kept = host.kept.bind(host)
        const edit = vi.spyOn(port, 'draftSetText').mockImplementationOnce(async () => {
          vi.spyOn(host, 'kept').mockImplementation((id) => ({ ...kept(id), revision: null }))
          return Promise.reject(receivedFailure({ code: 'DRAFT_CONFLICT', message: words.CHANGED_BEFORE_REMOVE, retry: 'no_retry', user_action: 'none' }))
        })
        const read = vi.spyOn(port, 'draftRead').mockResolvedValue({
          draftId, revision: '4', attachments: [{ handle: first }, { handle: other }]
        })
        const end = vi.spyOn(port, 'draftEnd').mockImplementationOnce(async () => { host.sent(SESSION) })
        const field = () => screen.getByRole('textbox', { name: 'Message this session' })
        const send = () => screen.getByRole('button', { name: 'Send' })
        const check = () => screen.getByRole('button', { name: 'Check draft files' })
        await person.type(field(), 'keep this note')
        await person.click(action === 'Send' ? send() : await reach(person, 'Queue'))
        await waitFor(() => expect(check()).toBeEnabled())
        expect(screen.getByRole('button', { name: 'Clear draft files, including shown.pdf' })).toBeEnabled()
        expect(edit).toHaveBeenCalledTimes(1)
        expect(send()).toBeDisabled()
        expect(read).not.toHaveBeenCalled()
        expect(end).not.toHaveBeenCalled()
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        await openRow(person)
        await waitFor(() => expect(check()).toBeEnabled())
        expect(send()).toBeDisabled()
        expect(field()).toHaveValue('keep this note')
        expect(read).not.toHaveBeenCalled()
        await person.click(check())
        const dialog = await review()
        expect(names(dialog)).toEqual(['shown.pdf', 'second.pdf'])
        const opening = controls.standings.tokenOf(SESSION)
        expect(read.mock.calls[0]?.[2]).toEqual({ opening, expected })
        await person.click(within(dialog).getByRole('button', { name: 'Back to draft' }))
        await waitFor(() => expect(dialog).not.toBeInTheDocument())
        await person.click(send())
        expect(edit).toHaveBeenCalledTimes(1)
        expect(end).not.toHaveBeenCalled()
        await person.click(check())
        const fresh = await review()
        await waitFor(() => expect(clear(fresh)).toBeEnabled())
        await person.click(clear(fresh))
        await waitFor(() => expect(fresh).not.toBeInTheDocument())
        expect(end).toHaveBeenCalledTimes(1)
        expect(end.mock.calls[0]?.[2]).toEqual({ opening, expected: { ...expected, revision: '4' } })
        await drafts.settled()
        expect(field()).toHaveValue('keep this note')
        expect(controls.drafts.all()).toMatchObject([{ text: 'keep this note', attachments: [] }])
        expect(controls.submissions).toBe(0)
      }, 15000)
    }

    it('offers review after an interrupted first bind with no local file card', async () => {
      const { port, controls } = fakeHost()
      controls.reachAsPhone({ rights: RIGHTS })
      const host = controls.pairedUploads
      host.keep(SESSION, handleOf('unseen'))
      const draftId = host.kept(SESSION).draftId
      if (!draftId) throw new Error('missing interrupted draft')
      host.kept(SESSION).attachments.length = 0
      const kept = host.kept.bind(host)
      vi.spyOn(host, 'kept').mockImplementation((id) => ({ ...kept(id), revision: null }))
      const read = vi.spyOn(port, 'draftRead').mockResolvedValue({
        draftId, revision: '9', attachments: [{ handle: handleOf('unseen') }]
      })
      const end = vi.spyOn(port, 'draftEnd').mockImplementation(async () => { host.sent(SESSION) })
      const { person } = await mountPhone(port, 'ios')
      expect(screen.queryByRole('button', { name: /^Remove \S+[.]pdf/ })).toBeNull()
      // The way off the phone needs no host answer: it shows beside the check.
      expect(await screen.findByRole('button', { name: 'Remove from phone' })).toBeEnabled()
      await person.click(await screen.findByRole('button', { name: 'Check draft files' }))
      const dialog = await review()
      expect(names(dialog)).toEqual(['unseen.pdf'])
      expect(end).not.toHaveBeenCalled()
      expect(read.mock.calls[0]?.[2].expected).toEqual({ draftId, revision: null, transferIds: [] })
      await waitFor(() => expect(clear(dialog)).toBeEnabled())
      await person.click(clear(dialog))
      await waitFor(() => expect(dialog).not.toBeInTheDocument())
      expect(end.mock.calls[0]?.[2].expected).toEqual({ draftId, revision: '9', transferIds: ['unseen'] })
      expect(end).toHaveBeenCalledTimes(1)
    })
  })

  for (const changed of ['draft', 'revision', 'membership', 'order'] as const) {
    it('refuses a stale Remove after a change of ' + changed, async () => {
      const { person, host, first, other, port } = await shownDraft()
      const remove = screen.getByRole('button', { name: /^Remove shown[.]pdf/ })
      const call = vi.spyOn(port, 'draftEnd')
      if (changed === 'draft') {
        host.sent(SESSION)
        host.keep(SESSION, first)
        host.keep(SESSION, other)
      } else if (changed === 'revision') host.setText(SESSION, 'another text')
      else if (changed === 'membership') host.keep(SESSION, handleOf('later'))
      else host.kept(SESSION).attachments.reverse()
      const current = structuredClone(host.kept(SESSION))
      await person.click(remove)
      await waitFor(() => { expect(call).toHaveBeenCalledTimes(1) })
      await waitFor(() => {
        expect(host.ended).toEqual([])
        expect(host.kept(SESSION)).toEqual(current)
        expect(screen.getAllByText('Added to this draft')).toHaveLength(current.attachments.length)
      })
      await person.click(await screen.findByRole('button', { name: /^Remove shown[.]pdf/ }))
      await waitFor(() => { expect(host.ended).toEqual([SESSION]) })
    })
  }

  it('recovers an interrupted draft without a bound Remove button when no file was confirmed', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS })
    const host = controls.pairedUploads
    host.keep(SESSION, handleOf('unfinished'))
    const prior = host.kept(SESSION).draftId
    host.kept(SESSION).attachments.length = 0
    const read = host.kept.bind(host)
    vi.spyOn(host, 'kept').mockImplementation((session) => {
      const current = read(session)
      return current.draftId === prior ? { ...current, revision: null } : current
    })
    const { person } = await mountPhone(port, 'ios')
    expect(screen.queryByRole('button', { name: /^Remove \S+[.]pdf/ })).toBeNull()
    await pick(person, 'next.pdf')
    const key = await started(controls)
    act(() => { host.finish(key) })
    await screen.findByText('Added to this draft')
    expect(host.kept(SESSION).attachments).toHaveLength(1)
    expect(host.started).toHaveLength(1)
  })

  async function interruptedFile() {
    const { port, controls } = fakeHost()
    controls.account.set(signedIn('aa'))
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    const host = controls.pairedUploads
    host.keep(SESSION, handleOf('shown'))
    const prior = host.kept(SESSION).draftId
    const kept = host.kept.bind(host)
    vi.spyOn(host, 'kept').mockImplementation((session) => {
      const current = kept(session)
      return current.draftId === prior ? { ...current, revision: null } : current
    })
    const { person, drafts, uploads } = await mountPhone(port, 'ios')
    await screen.findByText('Draft status unknown')
    await pick(person, 'next.pdf')
    const key = await started(controls)
    act(() => { host.finish(key) })
    await waitFor(() => {
      expect(lineOfFile('next.pdf').getByTestId('upload-line')).toHaveTextContent(words.REMOVE_FIRST)
    })
    return { person, controls, host, prior, key, port, drafts, uploads }
  }

  it('shows the new draft without the old Clear warning after a fresh pick', async () => {
    const { person, controls, host, prior } = await interruptedFile()
    await person.click(screen.getByRole('button', { name: 'Clear draft files, including shown.pdf' }))
    await waitFor(() => expect(host.ended).toEqual([SESSION]))
    await pick(person, 'fresh.pdf')
    const fresh = await started(controls, 2)
    act(() => { host.finish(fresh) })
    await waitFor(() => expect(lineOfFile('fresh.pdf').getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
    const next = lineOfFile('next.pdf')
    const current = host.kept(SESSION)
    expect(current.draftId).not.toBe(prior)
    expect(current.attachments).toHaveLength(1)
    expect(lineOfFile('fresh.pdf').getByRole('button', { name: 'Remove fresh.pdf from this draft' })).toBeEnabled()
    expect(next.getByTestId('upload-line')).not.toHaveTextContent(words.REMOVE_FIRST)
    expect(screen.queryByRole('button', { name: /^Clear draft files/ })).toBeNull()
    expect(next.getByRole('button', { name: /^Add/ })).toBeEnabled()
    expect(host.open().map((file) => file.fileName)).toEqual(['next.pdf'])
    expect(host.ended).toEqual([SESSION])
  })

  it('shows files in binding order after Add again and accepts the first Remove', async () => {
    const { person, controls, host, drafts, uploads, port } = await interruptedFile()
    const field = screen.getByRole('textbox', { name: 'Message this session' })
    await person.type(field, 'keep the typed message')
    await person.click(screen.getByRole('button', { name: 'Clear draft files, including shown.pdf' }))
    await waitFor(() => expect(host.ended).toEqual([SESSION]))
    const retained = host.open().find((file) => file.fileName === 'next.pdf')?.handle?.transfer_id
    expect(retained).toEqual(expect.any(String))
    await pick(person, 'fresh.pdf')
    const fresh = await started(controls, 2)
    act(() => { host.finish(fresh) })
    await waitFor(() => expect(lineOfFile('fresh.pdf').getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
    const first = uploads.snapshot().get(fresh)?.handle?.transfer_id
    expect(first).toEqual(expect.any(String))
    expect(first).not.toBe(retained)
    await person.click(lineOfFile('next.pdf').getByRole('button', { name: /^Add/ }))
    await waitFor(() => expect(screen.getAllByText('Added to this draft')).toHaveLength(2))
    await waitFor(() => expect(uploads.ready(SESSION)).toBe(true))
    await drafts.settled()
    const current = host.kept(SESSION)
    expect(current.attachments).toMatchObject([first, retained].map((transfer_id) => ({ handle: { transfer_id } })))
    const cards = screen.getAllByTestId('m-upload').map((row) => within(row).queryByText(technicalWordText('fresh.pdf')) ? 'fresh.pdf' : 'next.pdf')
    const stored = drafts.draft(SESSION).attachments.map((file) => file.transferId)
    const end = vi.spyOn(port, 'draftEnd')
    const turn = vi.spyOn(uploads, 'end')
    await person.click(lineOfFile('fresh.pdf').getByRole('button', { name: /^Remove fresh[.]pdf/ }))
    await act(async () => { await Promise.allSettled([turn.mock.results[0].value]) })
    expect.soft(cards).toEqual(['fresh.pdf', 'next.pdf'])
    expect.soft(stored).toEqual([first, retained])
    expect.soft(end.mock.calls[0]?.[2].expected).toEqual({
      draftId: current.draftId, revision: current.revision, transferIds: [first, retained]
    })
    expect(end).toHaveBeenCalledTimes(1)
    expect(host.ended).toEqual([SESSION, SESSION])
    expect(field).toHaveValue('keep the typed message')
    expect(host.open()).toEqual([])
    expect(controls.promptParams).toEqual([])
    expect(controls.queuedParams).toEqual([])
  })

  it('reads the interrupted revision after a refused bind before the first Clear', async () => {
    const { person, controls, host, port, uploads } = await shownDraft()
    const prior = host.kept(SESSION)
    expect(prior.revision).toEqual(expect.any(String))
    const kept = host.kept.bind(host)
    vi.spyOn(host, 'kept').mockImplementation((id) => ({ ...kept(id), revision: null }))
    const refresh = vi.spyOn(port, 'draftCreate')
    await pick(person, 'late.pdf')
    const key = await started(controls)
    act(() => { host.finish(key) })
    const clear = await screen.findByRole('button', { name: 'Clear draft files, including shown.pdf' })
    await waitFor(() => expect(clear).toBeEnabled())
    const reads = refresh.mock.calls.length
    const end = vi.spyOn(port, 'draftEnd')
    const turn = vi.spyOn(uploads, 'end')
    await person.click(clear)
    await act(async () => { await Promise.allSettled([turn.mock.results[0].value]) })
    expect.soft(reads).toBe(1)
    expect.soft(end.mock.calls[0]?.[2].expected).toEqual({
      draftId: prior.draftId, revision: null, transferIds: ['shown', 'second']
    })
    expect(end).toHaveBeenCalledTimes(1)
    expect(host.ended).toEqual([SESSION])
    expect(host.open().map((file) => file.fileName)).toEqual(['late.pdf'])
    expect(controls.promptParams).toEqual([])
    expect(controls.queuedParams).toEqual([])
  })

  for (const visit of ['stay', 'leave', 'reopen'] as const) {
    it(`checks the opening again before Clear (${visit})`, async () => {
      const { person, controls, host, prior, port, uploads, drafts } = await interruptedFile()
      const opening = controls.standings.tokenOf(SESSION)
      expect(opening).toEqual(expect.any(String))
      const cycle = uploads.cycle
      const clear = () => screen.getByRole('button', { name: 'Clear draft files, including shown.pdf' })
      const field = () => screen.getByRole('textbox', { name: 'Message this session' })
      await person.type(field(), 'keep this text')
      await drafts.settled()
      const before = structuredClone(host.kept(SESSION))
      expect(before).toMatchObject({ draftId: prior, revision: null, attachments: [{ handle: { transfer_id: 'shown' } }] })
      const end = vi.spyOn(port, 'draftEnd')
      const turn = vi.spyOn(uploads, 'end')
      const read = port.sessionRead.bind(port)
      let resume = () => {}
      const hold = new Promise<void>((resolve) => { resume = resolve })
      let paused = false
      vi.spyOn(port, 'sessionRead').mockImplementationOnce(async (...args) => {
        const reply = await read(...args)
        paused = true
        await hold
        return reply
      })
      await person.click(clear())
      await waitFor(() => expect(paused).toBe(true))
      expect(turn).toHaveBeenCalledTimes(1)
      expect(end).not.toHaveBeenCalled()
      if (visit !== 'stay') {
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        await screen.findByRole('button', { name: /Session 1/ })
        expect(controls.standings.leaves).toContainEqual({ sessionId: SESSION, opening })
      }
      if (visit === 'reopen') {
        await openRow(person)
        await screen.findByRole('textbox', { name: 'Message this session' })
        expect(controls.standings.tokenOf(SESSION)).not.toBe(opening)
      }
      expect(host.kept(SESSION)).toEqual(before)
      expect(uploads.cycle).toBe(cycle)
      await act(async () => {
        resume()
        await Promise.allSettled([turn.mock.results[0].value])
      })
      await drafts.settled()
      const result = {
        group: 'opening', visit, sameCycle: uploads.cycle === cycle,
        sameOpening: controls.standings.tokenOf(SESSION) === opening,
        end: end.mock.calls.length, ended: host.ended.length, unchanged: host.kept(SESSION).draftId === prior,
        kept: host.open().map((item) => item.fileName), prompts: controls.promptParams.length + controls.queuedParams.length
      }
      expect(result.sameCycle).toBe(true)
      expect(result.kept).toEqual(['next.pdf'])
      expect(result.prompts).toBe(0)
      if (visit === 'stay') {
        expect(end).toHaveBeenCalledTimes(1)
        expect(end.mock.calls[0]?.[2].expected).toEqual({ draftId: prior, revision: null, transferIds: ['shown'] })
        expect(end.mock.calls[0]?.[3]).toBe('aa')
        expect(host.ended).toEqual([SESSION])
      } else {
        expect(end, 'a past opening cannot clear the draft').not.toHaveBeenCalled()
        expect(host.ended).toEqual([])
        expect(host.kept(SESSION)).toEqual(before)
        if (visit === 'reopen') {
          await waitFor(() => expect(clear()).toBeEnabled())
          expect(field()).toHaveValue('keep this text')
          await person.click(clear())
          await waitFor(() => expect(host.ended).toEqual([SESSION]))
          expect(end).toHaveBeenCalledTimes(1)
        }
      }
    })
  }

  for (const change of ['same draft', 'new bind', 'replacement'] as const) {
    it(`keeps the warning with the interrupted draft (${change})`, async () => {
      const { person, controls, host, prior, uploads, drafts, port } = await interruptedFile()
      await pick(person, 'third.pdf')
      const key = await started(controls, 2)
      act(() => { host.finish(key) })
      const third = () => lineOfFile('third.pdf').getByTestId('upload-line')
      await waitFor(() => expect(third()).toHaveTextContent(words.REMOVE_FIRST))
      const clear = () => screen.getByRole('button', { name: 'Clear draft files, including shown.pdf' })
      expect(clear()).toBeEnabled()
      const field = screen.getByRole('textbox', { name: 'Message this session' })
      const message = 'review this draft'
      await person.type(field, message)
      await drafts.settled()
      const end = vi.spyOn(port, 'draftEnd')
      if (change === 'new bind') {
        await person.click(clear())
        await waitFor(() => expect(host.ended).toEqual([SESSION]))
        const next = lineOfFile('next.pdf')
        await person.click(next.getByRole('button', { name: /^Add/ }))
        await waitFor(() => expect(next.getByTestId('upload-line')).toHaveTextContent('Added to this draft'))
      } else {
        if (change === 'replacement') {
          host.sent(SESSION)
          host.keep(SESSION, handleOf('fresh'))
        }
        await act(async () => { await uploads.reconcile(SESSION) })
      }
      await drafts.settled()
      const kept = host.kept(SESSION)
      const result = {
        group: 'warning', change, sameDraft: kept.draftId === prior, revision: kept.revision,
        warning: third().textContent === words.REMOVE_FIRST,
        clear: screen.queryByRole('button', { name: /^Clear draft files/ }) !== null,
        advice: field.getAttribute('aria-describedby')?.split(' ').some((id) =>
          document.getElementById(id)?.textContent?.includes('Clear draft files')),
        ended: host.ended.length, open: host.open().map((item) => item.fileName),
        prompts: controls.promptParams.length + controls.queuedParams.length
      }
      expect(field).toHaveValue(message)
      expect(end).toHaveBeenCalledTimes(change === 'new bind' ? 1 : 0)
      expect(result.open).toContain('third.pdf')
      expect(result.prompts).toBe(0)
      expect(kept.attachments).toHaveLength(1)
      expect(result.sameDraft).toBe(change === 'same draft')
      expect(result.warning, 'a retained warning cannot clear a new draft').toBe(change === 'same draft')
      expect(result.clear).toBe(change === 'same draft')
      if (change !== 'same draft') {
        expect(result.advice).not.toBe(true)
        const name = change === 'new bind' ? 'next.pdf' : 'fresh.pdf'
        expect(lineOfFile(name).getByRole('button', { name: /^Remove/ })).toBeEnabled()
        expect(lineOfFile('third.pdf').getByRole('button', { name: /^Add/ })).toBeEnabled()
      }
    })
  }

  for (const action of ['clear', 'hide', 'change account'] as const) {
    it(`explains how to send text alone after an interrupted bind: ${action}`, async () => {
      const { person, controls, host } = await interruptedFile()
      const field = screen.getByRole('textbox', { name: 'Message this session' })
      const send = screen.getByRole('button', { name: 'Send' })
      const hint = 'To send text only, choose Remove from phone. Then choose Hide this file for each remaining upload.'
      const remaining = 'To send text only, choose Hide this file for each remaining upload.'
      const hide = () => screen.getByRole('button', { name: 'Hide this file, next.pdf' })
      expect(field).toHaveAccessibleDescription('Files still block text-only messages.')
      expect(screen.queryByText(hint)).toBeNull()
      await person.type(field, 'check the draft')
      expect(screen.getByText(hint)).toBeVisible()
      expect(field).toHaveAccessibleDescription(hint)
      expect(send).toBeDisabled()
      expect(send).toHaveAccessibleDescription(hint)
      const steer = await reach(person, 'Steer')
      expect(steer).toBeDisabled()
      expect(steer).toHaveAccessibleDescription(`Change the running turn now A steer carries text only. ${hint}`)
      const queue = await reach(person, 'Queue')
      expect(queue).toBeDisabled()
      expect(queue).toHaveAccessibleDescription(`Send after this turn ends ${hint}`)
      await person.keyboard('{Escape}')
      await screen.findByRole('button', { name: 'More ways to send' })

      if (action === 'change account') {
        act(() => {
          host.sent(SESSION)
          controls.account.set(signedIn('bb'))
          host.keep(SESSION, handleOf('other'))
        })
        await screen.findByRole('button', { name: /^Remove other[.]pdf/ })
        expect(screen.queryByRole('button', { name: /^Clear draft files/ })).toBeNull()
        expect(screen.queryByRole('button', { name: /^Hide this file/ })).toBeNull()
        expect(host.ended).toEqual([])
      } else {
        if (action === 'clear') {
          await person.click(screen.getByRole('button', { name: 'Clear draft files, including shown.pdf' }))
          await screen.findByText(remaining)
          expect(send).toBeDisabled()
          expect(send).toHaveAccessibleDescription(remaining)
          expect(host.ended).toEqual([SESSION])
        }
        await person.click(hide())
        if (action === 'clear') expect(send).toBeEnabled()
        else {
          expect(send).toBeDisabled()
          expect(send).toHaveAccessibleDescription(/Reopen the session or choose Remove from phone/)
          expect(screen.getByRole('button', { name: 'Clear draft files, including shown.pdf' })).toBeEnabled()
        }
        expect(host.kept(SESSION).attachments).toHaveLength(action === 'clear' ? 0 : 1)
        expect(host.open().map((file) => file.fileName)).toEqual(['next.pdf'])
      }
      expect(screen.queryByText(hint)).toBeNull()
      expect(screen.queryByText(remaining)).toBeNull()
      expect(field).toHaveValue('check the draft')
      expect(controls.promptParams).toHaveLength(0)
      expect(controls.queuedParams).toHaveLength(0)
    })
  }

  it('keeps a new file through a failed retry, hiding, reopening and clearing the earlier draft', async () => {
    const { person, controls, host, prior, key } = await interruptedFile()
    const warning = words.REMOVE_FIRST
    const clear = () => screen.getByRole('button', { name: 'Clear draft files, including shown.pdf' })
    const hide = () => screen.getByRole('button', { name: 'Hide this file, next.pdf' })
    const blocked = async () => {
      await waitFor(() => { expect(lineOfFile('next.pdf').getByTestId('upload-line').textContent).toBe(warning) })
      expect(clear()).toHaveTextContent('Clear draft files')
      expect(clear()).toHaveAccessibleDescription('Clears all files from this draft.')
      expect(hide()).toHaveTextContent('Hide this file')
      expect(screen.getByRole('button', { name: 'Add again' })).toBeEnabled()
      expect(host.ended).toEqual([])
      expect(host.kept(SESSION).draftId).toBe(prior)
      expect(host.kept(SESSION).attachments).toHaveLength(1)
      expect(host.open().map((file) => file.key)).toEqual([key])
    }
    const reopen = async () => {
      await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
      await openRow(person)
    }
    await blocked()
    await reopen()
    await person.click(await screen.findByRole('button', { name: 'Add again' }))
    await blocked()
    await person.click(hide())
    expect(screen.queryByText(technicalWordText('next.pdf'))).toBeNull()
    expect(clear()).toBeEnabled()
    expect(host.ended).toEqual([])
    expect(host.open().map((file) => file.key)).toEqual([key])
    await reopen()
    await person.click(await screen.findByRole('button', { name: 'Add to draft' }))
    await blocked()
    await person.click(clear())
    await waitFor(() => { expect(host.ended).toEqual([SESSION]) })
    expect(host.kept(SESSION).made).toBe(false)
    await waitFor(() => { expect(screen.queryByRole('button', { name: /^Clear draft files/ })).toBeNull() })
    expect(line()).not.toContain('Clear draft files')
    expect(hide()).toBeEnabled()
    await person.click(await screen.findByRole('button', { name: 'Add again' }))
    await screen.findByText('Added to this draft')
    expect(host.kept(SESSION).draftId).not.toBe(prior)
    expect(host.started).toHaveLength(1)
    expect(host.open()).toEqual([])
    expect(controls.promptParams).toHaveLength(0)
    expect(controls.queuedParams).toHaveLength(0)
  })

  for (const away of ['stay', 'earlier file', 'draft', 'reopen'] as const) {
    it(`keeps the chosen focus while Add again waits and fails: ${away}`, async () => {
      const { port, controls } = fakeHost()
      controls.reachAsPhone({ rights: RIGHTS })
      const host = controls.pairedUploads
      host.keep(SESSION, handleOf('shown'))
      const kept = host.kept.bind(host)
      vi.spyOn(host, 'kept').mockImplementation((id) => ({ ...kept(id), revision: null }))
      const { person } = await mountPhone(port, 'ios')
      await screen.findByText('Draft status unknown')
      await pick(person, 'next.pdf')
      const key = await started(controls)
      act(() => { host.finish(key) })
      const retry = await screen.findByRole('button', { name: 'Add again' })
      const bind = port.draftAddAttachment.bind(port)
      let release: () => void = () => undefined
      const pending = new Promise<void>((resolve) => { release = resolve })
      const request = vi.spyOn(port, 'draftAddAttachment').mockImplementationOnce(async (...args) => {
        await pending
        return bind(...args)
      })
      await person.click(retry)
      await waitFor(() => { expect(request).toHaveBeenCalledTimes(1) })
      expect(retry).toHaveFocus()
      expect(retry).toHaveAttribute('aria-busy', 'true')
      expect(retry).toHaveAttribute('aria-disabled', 'true')
      await person.keyboard('{Enter} ')
      await person.click(retry)
      expect(request).toHaveBeenCalledTimes(1)
      const field = screen.getByRole<HTMLTextAreaElement>('textbox', { name: 'Message this session' })
      const earlier = screen.getByRole('button', { name: /^Clear draft files/ })
      if (away === 'earlier file') act(() => { earlier.focus() })
      if (away === 'draft') {
        await person.type(field, 'keep this')
        field.setSelectionRange(2, 6)
      }
      if (away === 'reopen') {
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        await openRow(person)
        expect(retry).not.toBeInTheDocument()
      }
      const chosen = document.activeElement
      await act(async () => { release(); await pending })
      await waitFor(() => {
        const current = screen.getByRole('button', { name: 'Add again' })
        expect(current).not.toHaveAttribute('aria-busy', 'true')
        expect(current).not.toHaveAttribute('aria-disabled', 'true')
        if (away !== 'reopen') expect(current).toBe(retry)
        else expect(current).not.toHaveFocus()
      })
      if (away !== 'reopen') expect(document.activeElement).toBe(chosen)
      if (away === 'draft') expect([field.selectionStart, field.selectionEnd]).toEqual([2, 6])
      expect(request).toHaveBeenCalledTimes(1)
      expect(host.ended).toEqual([])
      expect(host.started).toHaveLength(1)
      expect(host.binds).toHaveLength(2)
    })
  }

  it('has its files shown on the composer as added to it, once each', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS })
    // The application answers a draft with each attachment carrying the handle it was bound with.
    controls.pairedUploads.keep(SESSION, handleOf('kept-1'))
    controls.pairedUploads.keep(SESSION, handleOf('kept-2'))
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await waitFor(() => {
      expect(screen.getAllByTestId('m-upload')).toHaveLength(2)
    })
    for (const name of ['kept-1.pdf', 'kept-2.pdf']) {
      expect(lineOfFile(name).getByTestId('upload-line')).toHaveTextContent('Added to this draft')
    }
  })
})

describe('a card the device stored, before the application has said what it holds', () => {
  it('J3: is checked, with no Cancel and a Remove that only takes it off the composer, while the files cannot be shown', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS })
    await port.deviceDraftSave({
      id: null,
      expectedRevision: null,
      sessionId: SESSION,
      applicationInstanceId: null,
      agentBindingRevision: null,
      state: 'open',
      text: '',
      attachments: [
        {
          transfer_id: 't-stored',
          environment_id: 'e',
          byte_len: '9',
          content_digest: 'c'.repeat(64),
          declared_media_type: 'application/pdf',
          original_file_name: 'stored.pdf',
          presented_as_image: false,
          session_id: null,
          preview: null,
          published_at_ms: '1',
          expires_at_ms: '2',
          submitted: false
        }
      ]
    })
    // The application's list cannot be read, so the files of the session are not shown.
    const listing = vi.spyOn(port, 'uploadsOpen').mockRejectedValue(new Error('not in contact'))
    const cancel = vi.spyOn(port, 'uploadCancel')
    const end = vi.spyOn(port, 'draftEnd')
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    const row = await screen.findByTestId('m-upload')
    await waitFor(() => {
      expect(listing).toHaveBeenCalled()
    })
    expect(within(row).getByTestId('upload-line')).toHaveTextContent('Checking with the host')
    expect(within(row).queryByRole('button', { name: /^Cancel/ })).toBeNull()
    const local = within(row).getByRole('button', { name: 'Remove stored.pdf' })
    await waitFor(() => expect(local).toBeEnabled())
    await person.click(local)
    expect(screen.queryByTestId('m-upload')).toBeNull()
    expect(cancel).not.toHaveBeenCalled()
    expect(end).not.toHaveBeenCalled()
  })

  it('J3c: an offline stored card says uploaded and offers no remote action', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS })
    const stored = {
      transfer_id: 't-stored',
      environment_id: 'e',
      byte_len: '9',
      content_digest: 'c'.repeat(64),
      declared_media_type: 'application/pdf',
      original_file_name: 'stored.pdf',
      presented_as_image: false,
      session_id: null,
      preview: null,
      published_at_ms: '1',
      expires_at_ms: '2',
      submitted: false
    }
    // The device keeps the draft with the file, and the application holds the same file on its draft.
    controls.pairedUploads.keep(SESSION, stored)
    await port.deviceDraftSave({
      id: null,
      expectedRevision: null,
      sessionId: SESSION,
      applicationInstanceId: null,
      agentBindingRevision: null,
      state: 'open',
      text: '',
      attachments: [stored]
    })
    const cancel = vi.spyOn(port, 'uploadCancel')
    const end = vi.spyOn(port, 'draftEnd')
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await waitFor(() => {
      expect(lineOfFile('stored.pdf').getByTestId('upload-line')).toHaveTextContent('Added to this draft')
    })
    // The host stops answering while the draft is open: the card is drawn from what the device keeps.
    act(() => {
      controls.setConnected(false, 'the host stopped answering')
    })
    const card = await waitFor(() => {
      const found = document.querySelector<HTMLElement>('.m-attachment')
      expect(found).not.toBeNull()
      return within(found as HTMLElement)
    })
    expect(screen.queryByTestId('m-upload')).toBeNull()
    expect(card.getByText(/uploaded/)).toBeInTheDocument()
    expect(card.queryByRole('button', { name: /^Cancel/ })).toBeNull()
    await person.click(card.getByRole('button', { name: 'Remove stored.pdf from this draft' }))
    expect(document.querySelector('.m-attachment')).toBeNull()
    expect(cancel).not.toHaveBeenCalled()
    expect(end).not.toHaveBeenCalled()
  })
})

describe('a file whose bind the application refuses for want of a record of it', () => {
  it('Q1d: keeps the refusal on its card, with Remove and no Add or Cancel, and Remove drops the card without ending the draft', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS })
    controls.pairedUploads.leave([
      {
        key: 'published-1',
        state: 'published',
        sessionId: SESSION,
        fileName: 'published-1.bin',
        byteLen: 9,
        acknowledgedChunks: 0,
        chunks: 0,
        stage: null,
        handle: {
          transfer_id: '99999999-9999-4999-8999-000000000777',
          environment_id: 'e',
          byte_len: '9',
          content_digest: 'c'.repeat(64),
          declared_media_type: 'application/octet-stream',
          original_file_name: 'published-1.bin',
          presented_as_image: false,
          session_id: null,
          preview: null,
          published_at_ms: '1',
          expires_at_ms: '2',
          submitted: false
        },
        said: null
      }
    ])
    controls.pairedUploads.refuseNextBind({ code: 'INVALID_ARGUMENT', message: words.NO_OPEN_UPLOAD })
    const cancel = vi.spyOn(port, 'uploadCancel')
    const end = vi.spyOn(port, 'draftEnd')
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await person.click(await screen.findByRole('button', { name: 'Add to draft' }))
    // The announcement of the outcome comes whatever the row says; then the row's words are read.
    await screen.findByText(/^published-1\.bin: /)
    const row = screen.getByTestId('m-upload')
    expect(within(row).getByTestId('upload-line')).toHaveTextContent(words.NO_LONGER_HELD)
    expect(within(row).queryByRole('button', { name: /^Add/ })).toBeNull()
    expect(within(row).queryByRole('button', { name: /^Cancel/ })).toBeNull()
    await person.click(within(row).getByRole('button', { name: 'Remove published-1.bin' }))
    expect(screen.queryByTestId('m-upload')).toBeNull()
    expect(cancel).not.toHaveBeenCalled()
    expect(end).not.toHaveBeenCalled()
  })
})

describe('what the picker offers on a paired host', () => {
  it('names whom to ask when the device may not send files, and offers none', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: ['session.view', 'agent.prompt'] })
    render(
      <AppProvider port={port}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    expect(await screen.findByTestId('attach-reason')).toHaveTextContent(words.NO_RIGHT_TO_SEND)
    // The control that opens the choices is off, so no choice can be reached and none is drawn.
    expect(await attachControl()).toBeDisabled()
    expect(screen.queryByRole('group', { name: 'Add an attachment', hidden: true })).toBeNull()
  })
})

describe('the files on the draft go with the prompt that names it', () => {
  it('sets the text on the draft and sends the draft, with no inline text', async () => {
    const { controls, person } = await open()
    await pick(person)
    const key = await started(controls)
    act(() => {
      controls.pairedUploads.finish(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'read the file')
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(controls.promptParams).toHaveLength(1)
    })
    expect(controls.pairedUploads.texts).toEqual([{ sessionId: SESSION, text: 'read the file' }])
    const sent = controls.promptParams[0]
    expect(sent?.draft_id).toBe('00000000-0000-4000-8000-000000000001')
    expect(sent?.text).toBeNull()
  })

  it('takes the files that went with a taken prompt off the composer, and keeps the next file', async () => {
    const { controls, person } = await open()
    await pick(person, 'sent.pdf')
    const key = await started(controls)
    act(() => {
      controls.pairedUploads.finish(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'read the file')
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(controls.promptParams).toHaveLength(1)
    })
    await waitFor(() => {
      expect(screen.queryByText('sent.pdf')).toBeNull()
    })
    expect(screen.queryByTestId('draft-attachments')).toBeNull()
    // The next file is the person's own, and is not taken with the one that was sent.
    await pick(person, 'next.pdf')
    await started(controls, 2)
    expect(screen.getByText('next.pdf')).toBeInTheDocument()
  })

  it('keeps the files bound to the draft when the host did not confirm the prompt, so taking one off still ends the draft the application keeps', async () => {
    const { controls, person, port } = await open()
    await pick(person, 'kept.pdf')
    const key = await started(controls)
    act(() => {
      controls.pairedUploads.finish(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    // The application keeps the draft, with its file, when nobody knows what became of the prompt.
    // The file is still bound to it on the screen, so that taking it off ends that draft and no
    // later prompt carries a file the person no longer sees.
    const end = vi.spyOn(port, 'draftEnd')
    const before = controls.pairedUploads.kept(SESSION)
    expect(before.revision).toBe('2')
    controls.pairedUploads.interruptNextPrompt()
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'read the file')
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(controls.promptParams).toHaveLength(1)
    })
    const held = controls.pairedUploads.kept(SESSION)
    expect(held).toMatchObject({ draftId: before.draftId, revision: '3', attachments: before.attachments })
    await person.click(await screen.findByRole('button', { name: /^Remove kept.pdf/ }))
    await waitFor(() => {
      expect(controls.pairedUploads.ended).toEqual([SESSION])
    })
    expect(end).toHaveBeenCalledTimes(1)
    expect(end.mock.calls[0]?.[2].expected).toEqual({
      draftId: held.draftId, revision: '3', transferIds: [controls.pairedUploads.binds[0]?.transfer_id]
    })
  })

  it('sends inline text when no file is bound', async () => {
    const { controls, person } = await open()
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'hello')
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(controls.promptParams).toHaveLength(1)
    })
    expect(controls.promptParams[0]).toMatchObject({ draft_id: null, text: 'hello' })
    expect(controls.pairedUploads.texts).toEqual([])
  })

  it('keeps the bound files on the composer when the draft could not be ended, so none goes with a later prompt unseen', async () => {
    const { controls, person } = await open()
    await pick(person, 'one.pdf')
    const first = await started(controls)
    act(() => {
      controls.pairedUploads.finish(first)
    })
    await waitFor(() => {
      expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
    })
    controls.pairedUploads.refuseNextEnd()
    await person.click(screen.getByRole('button', { name: /^Remove one.pdf/ }))
    await waitFor(() => {
      expect(controls.pairedUploads.ended).toEqual([])
    })
    expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
    // The person is told, in the application's own words, that it was not removed.
    expect(await screen.findByText('The host is not connected')).toBeInTheDocument()
  })

  it('says the file was not removed when the refusal of the end carries no words', async () => {
    const { controls, person } = await open()
    await pick(person, 'one.pdf')
    const first = await started(controls)
    act(() => {
      controls.pairedUploads.finish(first)
    })
    await waitFor(() => {
      expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
    })
    controls.pairedUploads.refuseNextEnd({ code: 'HOST_NOT_CONFIGURED', message: '' })
    await person.click(screen.getByRole('button', { name: /^Remove one.pdf/ }))
    expect(await screen.findByText('one.pdf was not removed.')).toBeInTheDocument()
    expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
  })

  it('ends the draft when a bound file is removed, and takes every file bound to it off the composer', async () => {
    const { controls, person } = await open()
    await pick(person, 'one.pdf')
    const first = await started(controls)
    act(() => {
      controls.pairedUploads.finish(first)
    })
    await waitFor(() => {
      expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
    })
    await pick(person, 'two.pdf')
    const second = await started(controls, 2)
    act(() => {
      controls.pairedUploads.finish(second)
    })
    await waitFor(() => {
      expect(screen.getAllByText('Added to this draft')).toHaveLength(2)
    })
    await person.click(screen.getByRole('button', { name: 'Remove one.pdf and the other files kept with this draft' }))
    await waitFor(() => {
      expect(screen.queryByTestId('m-upload')).toBeNull()
    })
    expect(controls.pairedUploads.ended).toEqual([SESSION])
  })
})

describe('the phone steering the running turn on a paired host (KR-REQ-13.12)', () => {
  it('turns Steer off while the draft carries files, and says that a steer carries text only', async () => {
    const { controls, person } = await open()
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'use the other file')
    const steer = await reach(person, 'Steer')
    expect(steer).toBeEnabled()
    expect(screen.queryByText(/A steer carries text only/)).toBeNull()

    await pick(person)
    const key = await started(controls)
    act(() => {
      controls.pairedUploads.finish(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })

    expect(await reach(person, 'Steer')).toBeDisabled()
    expect(
      screen.getByText('A steer carries text only. Remove the files on this draft to steer with it.')
    ).toBeInTheDocument()
    expect(await reach(person, 'Steer')).toHaveAccessibleDescription(
      /A steer carries text only/
    )
  })
})

describe('the phone queueing a prompt with files on a paired host (KR-REQ-13.12)', () => {
  /** Binds one file to the draft and writes the text a prompt would carry. */
  async function withFileAndText(): Promise<Awaited<ReturnType<typeof open>>> {
    const opened = await open()
    await pick(opened.person)
    const key = await started(opened.controls)
    act(() => {
      opened.controls.pairedUploads.finish(key)
    })
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    await opened.person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'then read the file')
    return opened
  }

  describe('receipt recovery with a saved WebView submission', () => {
    const note = 'then read the file'
    const field = () => screen.getByRole('textbox', { name: 'Message this session' })
    const send = () => screen.getByRole('button', { name: 'Send' })
    const saved = () => restore(deviceStore(localStorage)).submissions

    afterEach(() => {
      cleanup()
      localStorage.removeItem(SUBMISSIONS_KEY)
      localStorage.removeItem('kr.mobile.run')
    })

    async function submit() {
      const { port, controls } = fakeHost()
      controls.reachAsPhone({ rights: RIGHTS })
      const first = await mountPhone(port, 'ios', localStorage)
      await pick(first.person)
      const key = await started(controls)
      act(() => { controls.pairedUploads.finish(key) })
      await waitFor(() => expect(line()).toBe('Added to this draft'))
      await first.person.type(field(), note)
      const originalRead = port.actionRead.bind(port)
      const read = vi.spyOn(port, 'actionRead')
      const end = vi.spyOn(port, 'draftEnd')
      controls.leaveNextSendUnconfirmed()
      await first.person.click(send())
      await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
      await first.drafts.settled()
      const host = controls.pairedUploads
      const id = host.kept(SESSION).submittedActionId
      if (!id) throw new Error('Missing submission marker')
      await waitFor(() => expect(saved()).toMatchObject([{ actionId: id, text: note, shown: { files: true } }]))
      expect(saved()[0].storedDraftId).toBeTruthy()
      expect(saved()[0]).toMatchObject({
        pairedDraft: { draftId: host.kept(SESSION).draftId, revision: '3', transferIds: [host.binds[0].transfer_id] }
      })
      expect(controls.submissions).toBe(1)
      return { ...first, port, host, controls, id, read, end, originalRead }
    }

    for (const outcome of ['removed', 'retained', 'changed'] as const) {
      it('restores the right note when the receipt wins the restart race and the draft is ' + outcome, async () => {
        const { port, controls, host, read, end, id } = await submit()
        cleanup()
        expect(saved()[0].actionId).toBe(id)
        if (outcome === 'changed') host.setText(SESSION, 'Another window edited this draft')
        const retiring = vi.spyOn(host, 'settlePrompt')
        if (outcome === 'retained') retiring.mockImplementation(() => undefined)

        // Let the ordinary receipt reader run before the native file list reaches the new store.
        let resume = () => {}
        const delayed = new Promise<void>(resolve => { resume = resolve })
        const create = port.draftCreate.bind(port)
        const held = vi.spyOn(port, 'draftCreate').mockImplementation(async (...args) => {
          await delayed
          return create(...args)
        })
        controls.readReceiptsAs('applied')
        const next = await mountPhone(port, 'ios', localStorage)
        try {
          await waitFor(() => expect(retiring).toHaveBeenCalledWith(SESSION, id, true))
          await waitFor(() => expect(held).toHaveBeenCalled())
          expect(next.uploads.ready(SESSION)).toBe(false)
          expect(read.mock.calls[1]).toEqual([{ action_id: id, session_id: SESSION }, controls.standings.tokenOf(SESSION), 'pairedDraft'])
        } finally {
          await act(async () => { resume(); await delayed })
        }
        await waitFor(() => expect(next.uploads.ready(SESSION)).toBe(true))
        await waitFor(() => expect(saved()).toEqual([]))
        await next.drafts.settled()
        const removed = outcome === 'removed'
        expect(host.kept(SESSION).made).toBe(!removed)
        expect(host.kept(SESSION).submittedActionId).toBe(outcome === 'retained' ? id : null)
        expect({
          files: screen.queryAllByTestId('m-upload').length,
          note: (field() as HTMLTextAreaElement).value,
          saved: controls.drafts.all().map(draft => draft.text)
        }).toEqual({
          files: removed ? 0 : 1, note: removed ? '' : note, saved: removed ? [] : [note]
        })
        if (outcome === 'retained') {
          expect(send()).toBeDisabled()
          expect(await screen.findByRole('button', { name: 'Check draft files' })).toBeEnabled()
        }
        expect(controls.submissions).toBe(1)
        expect(end).not.toHaveBeenCalled()
      }, 30_000)
    }

    for (const initial of ['failed lookup', 'accepted'] as const) {
      it('protects a recovered native marker after a restart with ' + initial, async () => {
        const { port, controls, host, id, read, end } = await submit()
        cleanup()
        localStorage.removeItem(SUBMISSIONS_KEY)
        expect(saved()).toEqual([])
        const failed = initial === 'failed lookup'
        if (failed) read.mockRejectedValueOnce(new Error('Receipt unavailable'))
        else controls.readReceiptsAs('accepted')
        const next = await mountPhone(port, 'ios', localStorage)
        const words = failed
          ? 'The earlier prompt is unconfirmed. Sending again could run it twice.'
          : 'The host is still processing the earlier prompt.'
        await waitFor(() => {
          expect(screen.getAllByRole('status').find(node => node.textContent === words)).toBeVisible()
        }, { timeout: 3000 })
        const check = screen.getByRole('button', { name: 'Check again' })
        expect(send()).toBeDisabled()
        expect(field()).toBeEnabled()
        await next.person.type(field(), ' later')
        await next.drafts.settled()
        expect(host.kept(SESSION).submittedActionId).toBe(id)
        expect(field()).toHaveValue(note + ' later')
        expect(send()).toBeDisabled()
        controls.readReceiptsAs('applied')
        await next.person.click(check)
        await waitFor(() => expect(host.kept(SESSION).made).toBe(false))
        await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
        await next.drafts.settled()
        expect(field()).toHaveValue(note + ' later')
        expect(controls.drafts.all().map(draft => draft.text)).toEqual([note + ' later'])
        expect(read.mock.calls.slice(1)).toEqual([
          [{ action_id: id, session_id: SESSION }, controls.standings.tokenOf(SESSION), 'pairedDraft'],
          [{ action_id: id, session_id: SESSION }, controls.standings.tokenOf(SESSION), 'pairedDraft']
        ])
        expect(controls.submissions).toBe(1)
        expect(end).not.toHaveBeenCalled()
      }, 30_000)
    }

    it('rechecks a tracked applied marker after leaving the session before the reply', async () => {
      const { controls, host, person, id, read, end, originalRead } = await submit()
      const first = controls.standings.tokenOf(SESSION)
      let resume = () => {}
      const gate = new Promise<void>(resolve => { resume = resolve })
      // The outgoing worker can report delivery but cannot finish the local cleanup.
      const retirement = vi.spyOn(host, 'settlePrompt').mockImplementationOnce(() => undefined)
      controls.readReceiptsAs('applied')
      read.mockImplementationOnce(async (...args) => {
        const answer = await originalRead(...args)
        await gate
        return answer
      })
      act(() => { document.dispatchEvent(new Event('visibilitychange')) })
      await waitFor(() => expect(retirement).toHaveBeenCalledWith(SESSION, id, true))
      await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
      await waitFor(() => expect(controls.standings.tokenOf(SESSION)).toBeUndefined())
      await act(async () => { resume(); await gate })
      expect(saved().map(entry => entry.actionId)).toEqual([id])
      expect(host.kept(SESSION).submittedActionId).toBe(id)
      await openRow(person)
      const current = controls.standings.tokenOf(SESSION)
      expect(current).toBeTruthy()
      expect(current).not.toBe(first)
      await waitFor(() => expect(saved()).toEqual([]))
      await waitFor(() => expect(read).toHaveBeenCalledTimes(3), { timeout: 3000 })
      expect(read.mock.calls[2]).toEqual([{ action_id: id, session_id: SESSION }, current, 'pairedDraft'])
      await waitFor(() => expect(host.kept(SESSION).made).toBe(false))
      await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
      expect(controls.submissions).toBe(1)
      expect(end).not.toHaveBeenCalled()
    }, 30_000)

    it('keeps the applied marker and editable note after a refused Clear and reopen', async () => {
      const { controls, host, person, id, end } = await submit()
      const savedFiles = structuredClone(host.kept(SESSION))
      vi.spyOn(host, 'settlePrompt').mockImplementation(() => undefined)
      controls.readReceiptsAs('applied')
      act(() => { document.dispatchEvent(new Event('visibilitychange')) })
      const check = () => screen.getByRole('button', { name: 'Check draft files' })
      await waitFor(() => expect(check()).toBeEnabled())
      await person.click(check())
      const dialog = await screen.findByRole('dialog', { name: 'Review draft files' })
      const clear = within(dialog).getByRole('button', { name: 'Clear draft files' })
      await waitFor(() => expect(clear).toBeEnabled())
      host.refuseNextEnd({ code: 'DRAFT_CONFLICT', message: words.CHANGED_BEFORE_REMOVE })
      await person.click(clear)
      const warning = 'Clear failed. The files are still on this draft.'
      await waitFor(() => expect(document.querySelector('.toast .toast-text')).toHaveTextContent(warning))
      await waitFor(() => {
        const live = Array.from(document.querySelectorAll('[data-announcements][aria-live="polite"] p'))
          .filter(row => row.textContent === warning)
        expect(live).toHaveLength(1)
        expect(live[0].closest('[aria-hidden="true"], [inert], [role="dialog"]')).toBeNull()
      }, { timeout: 2500 })
      expect(host.kept(SESSION)).toEqual(savedFiles)
      expect(host.kept(SESSION).submittedActionId).toBe(id)
      expect(send()).toBeDisabled()
      await person.type(field(), ' later')
      await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
      await openRow(person)
      await waitFor(() => expect(check()).toBeEnabled())
      expect(send()).toBeDisabled()
      expect(field()).toHaveValue(note + ' later')
      expect(host.kept(SESSION)).toEqual(savedFiles)
      expect(controls.submissions).toBe(1)
      expect(end).toHaveBeenCalledTimes(1)
      expect(host.ended).toEqual([])
    }, 30_000)

    it('keeps the note and files when direct success cannot remove the marked draft', async () => {
      const { port, controls, person, drafts } = await withFileAndText()
      const host = controls.pairedUploads
      const capture = host.capturePrompt.bind(host)
      vi.spyOn(host, 'capturePrompt').mockImplementationOnce((...args) => {
        capture(...args)
        return () => undefined
      })
      vi.spyOn(host, 'settlePrompt').mockImplementation(() => undefined)
      const dispatch = vi.spyOn(port, 'composerSubmit')
      const end = vi.spyOn(port, 'draftEnd')
      await person.click(send())
      await waitFor(() => expect(dispatch).toHaveBeenCalledTimes(1))
      const id = host.kept(SESSION).submittedActionId
      expect(id).toBeTruthy()
      await expect(dispatch.mock.results[0].value).resolves.toMatchObject({ action_id: id, receipt: { action_id: id, state: 'applied' } })
      await waitFor(() => expect(screen.getByRole('button', { name: 'Check draft files' })).toBeEnabled(), { timeout: 3000 })
      await drafts.settled()
      expect(field()).toHaveValue(note)
      expect(controls.drafts.all().map(draft => draft.text)).toEqual([note])
      expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
      expect(send()).toBeDisabled()
      expect(controls.submissions).toBe(1)
      expect(end).not.toHaveBeenCalled()
    }, 30_000)

    it('keeps the submission marker during a pending discard until an explicit check confirms removal', async () => {
      const { port, controls, host, id, read, end, person } = await submit()
      const kept = host.kept.bind(host)
      vi.spyOn(host, 'kept').mockImplementation(session => {
        const current = kept(session)
        return current.made ? { ...current, discardPending: true } : current
      })
      const review = vi.spyOn(port, 'draftRead').mockImplementationOnce(async () => {
        host.sent(SESSION)
        return null
      })
      controls.readReceiptsAs('applied')
      act(() => { document.dispatchEvent(new Event('visibilitychange')) })
      await waitFor(() => expect(read).toHaveBeenCalledTimes(2))
      const check = await screen.findByRole('button', { name: 'Check draft files' }, { timeout: 3000 })
      await waitFor(() => expect(check).toBeEnabled())
      expect(host.kept(SESSION)).toMatchObject({ made: true, submittedActionId: id, discardPending: true })
      expect(field()).toHaveValue(note)
      expect(send()).toBeDisabled()
      expect(review).not.toHaveBeenCalled()
      await person.click(check)
      await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
      expect(review).toHaveBeenCalledTimes(1)
      expect(host.kept(SESSION).made).toBe(false)
      expect(field()).toHaveValue(note)
      expect(controls.submissions).toBe(1)
      expect(end).not.toHaveBeenCalled()
    }, 30_000)
  })

  for (const state of ['original note', 'newer note', 'replacement draft'] as const) {
    it('checks an applied send after a later bind with the ' + state, async () => {
      const { controls, person, port, drafts, uploads } = await withFileAndText()
      const host = controls.pairedUploads
      const field = () => screen.getByRole('textbox', { name: 'Message this session' })
      const send = screen.getByRole('button', { name: 'Send' })
      const read = vi.spyOn(port, 'actionRead')
      const end = vi.spyOn(port, 'draftEnd')
      controls.leaveNextSendUnconfirmed()
      await person.click(send)
      await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
      await drafts.settled()
      const first = host.kept(SESSION)
      const id = read.mock.calls[0][0].action_id
      expect(first).toMatchObject({ revision: '3', submittedActionId: id })
      expect(first.attachments).toHaveLength(1)
      const original = host.binds[0].transfer_id
      const replacement = state === 'replacement draft'
      if (replacement) host.sent(SESSION)
      await pick(person, 'later.pdf', 17)
      const next = await started(controls, 2)
      act(() => { host.finish(next) })
      await waitFor(() => expect(uploads.snapshot().get(next)?.phase.kind).toBe('bound'), { timeout: 4000 })
      const added = host.binds[1].transfer_id
      expect(added).not.toBe(original)
      const expected = replacement ? [added] : [original, added]
      const updated = structuredClone(host.kept(SESSION))
      expect(updated.draftId === first.draftId).toBe(!replacement)
      expect(updated).toMatchObject({
        revision: replacement ? '2' : '4', submittedActionId: null,
        attachments: expected.map(transfer_id => ({ handle: { transfer_id } }))
      })
      if (state === 'newer note') await person.type(field(), ' again')
      await drafts.settled()
      expect(send).toBeDisabled()
      controls.readReceiptsAs('applied')
      act(() => { document.dispatchEvent(new Event('visibilitychange')) })
      const params = { session_id: SESSION, action_id: id }
      const opening = controls.standings.tokenOf(SESSION)
      const paired = [params, opening, 'pairedDraft']
      const reads = replacement ? [paired, paired, [params, opening]] : [paired, paired]
      await waitFor(() => expect(read.mock.calls).toStrictEqual(reads))
      await waitFor(() => expect(screen.queryByTestId('composer-send-anyway')).toBeNull())
      await waitFor(() => expect(uploads.ready(SESSION)).toBe(true))
      await drafts.settled()
      const note = state === 'original note' ? '' : state === 'newer note' ? 'then read the file again' : 'then read the file'
      const snapshot = () => ({
        text: (field() as HTMLTextAreaElement).value,
        files: drafts.draft(SESSION).attachments.map(file => file.transferId)
      })
      await waitFor(() => expect(snapshot()).toEqual({ text: note, files: expected }), { timeout: 2500 })
      await drafts.settled()
      expect(controls.drafts.all().map(row => [row.text, row.attachments.map(file => file.transfer_id)]))
        .toContainEqual([note, expected])
      expect(host.kept(SESSION)).toEqual(updated)
      expect(read.mock.calls).toStrictEqual(reads)
      expect(controls.submissions).toBe(1)
      expect(end).not.toHaveBeenCalled()
    }, 30_000)
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const scenario of ['retained', 'failed first read', 'restart', 'paused', 'unreachable', 'edited', 'new file'] as const) {
      it(`checks the marked paired draft on a later ${action} receipt with ${scenario}`, async () => {
        const { controls, port, person, drafts } = await withFileAndText()
        const host = controls.pairedUploads
        const field = () => screen.getByRole('textbox', { name: 'Message this session' })
        const send = () => screen.getByRole('button', { name: 'Send' })
        const original = port.actionRead.bind(port)
        const read = vi.spyOn(port, 'actionRead')
        const end = vi.spyOn(port, 'draftEnd')
        const edit = vi.spyOn(port, 'draftSetText')
        controls.leaveNextSendUnconfirmed()
        await person.click(action === 'Send' ? send() : await reach(person, 'Queue'))
        await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
        await drafts.settled()
        const saved = host.kept(SESSION)
        const actionId = saved.submittedActionId
        if (!actionId) throw new Error('The host lost the submitted action')
        expect(read.mock.calls[0]?.[0].action_id).toBe(actionId)
        expect(field()).toHaveValue('then read the file')
        if (scenario === 'restart' || scenario === 'paused' || scenario === 'unreachable') {
          cleanup()
          let resume = () => {}
          if (scenario === 'paused') {
            const held = new Promise<void>((resolve) => { resume = resolve })
            read.mockImplementationOnce(async (...args) => { await held; return original(...args) })
          }
          if (scenario === 'unreachable') read.mockRejectedValueOnce(new Error('no receipt'))
          else controls.readReceiptsAs('applied')
          const reopened = await mountPhone(port, 'ios')
          await waitFor(() => expect(read).toHaveBeenCalledTimes(2))
          expect(read.mock.calls[1]).toEqual([
            { action_id: actionId, session_id: SESSION }, controls.standings.tokenOf(SESSION), 'pairedDraft'
          ])
          await reopened.drafts.settled()
          if (scenario === 'paused') {
            expect(send()).toBeDisabled()
            await reopened.person.type(field(), ' more')
            await reopened.person.click(send())
            expect(controls.submissions).toBe(1)
            act(() => resume())
          }
          if (scenario !== 'unreachable') {
            await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull())
            expect(host.kept(SESSION).made).toBe(false)
          } else {
            expect(host.kept(SESSION)).toEqual(saved)
          }
          await reopened.person.type(field(), ' again')
          expect(field()).toHaveValue(scenario === 'paused' ? 'then read the file more again' : 'then read the file again')
        } else {
          const retained = scenario === 'retained' || scenario === 'failed first read'
          if (retained) vi.spyOn(host, 'settlePrompt').mockImplementationOnce(() => undefined)
          if (scenario === 'failed first read') vi.spyOn(port, 'draftCreate').mockRejectedValueOnce(new Error('No first read'))
          if (scenario === 'edited') host.setText(SESSION, 'another window')
          if (scenario === 'new file') {
            const first = drafts.draft(SESSION).attachments[0].handle!
            host.keep(SESSION, { ...first, transfer_id: '00000000-0000-4000-8000-000000000091', original_file_name: 'other.pdf' })
          }
          const remaining = structuredClone(host.kept(SESSION))
          controls.readReceiptsAs('applied')
          act(() => { document.dispatchEvent(new Event('visibilitychange')) })
          await waitFor(() => expect(read).toHaveBeenCalledTimes(2), { timeout: 6000 })
          await waitFor(() => expect(screen.queryByTestId('composer-send-anyway')).toBeNull())
          await drafts.settled()
          expect(host.kept(SESSION)).toEqual(remaining)
          expect(field()).toHaveValue('then read the file')
          if (retained) {
            const check = await screen.findByRole('button', { name: 'Check draft files' })
            expect(send()).toBeDisabled()
            expect(controls.drafts.all().map(d => d.text)).toEqual(['then read the file'])
            await person.type(field(), ' more')
            expect(field()).toHaveValue('then read the file more')
            await waitFor(() => expect(check).toBeEnabled())
            await person.click(check)
            const dialog = await screen.findByRole('dialog', { name: 'Review draft files' })
            expect(dialog).toHaveTextContent('report.pdf')
            expect(within(dialog).getByRole('button', { name: 'Clear draft files' })).toBeVisible()
          } else {
            expect(remaining.submittedActionId).toBeNull()
            // A changed native note or an extra file at the same revision does not prove a later bind.
            if (scenario === 'new file') {
              expect(remaining.revision).toBe(saved.revision)
              expect(screen.getAllByTestId('m-upload')).toHaveLength(2)
            }
            expect(send()).toBeDisabled()
            expect(await screen.findByRole('button', { name: 'Check draft files' })).toBeEnabled()
          }
        }
        expect(controls.submissions).toBe(1)
        expect(edit).toHaveBeenCalledTimes(1)
        expect(end).not.toHaveBeenCalled()
      }, 15000)
    }
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const change of ['a retained marker', 'an edit', 'a local edit during refresh', 'a native edit during refresh'] as const) {
      it(`checks the saved files on return after an applied ${action} with ${change}`, async () => {
        const { controls, port, person } = await withFileAndText()
        const host = controls.pairedUploads
        const send = () => screen.getByRole('button', { name: 'Send' })
        const check = () => screen.getByRole('button', { name: 'Check draft files' })
        const read = vi.spyOn(port, 'actionRead')
        const end = vi.spyOn(port, 'draftEnd')
        vi.spyOn(host, 'settlePrompt').mockImplementation(() => undefined)
        controls.leaveNextSendUnconfirmed()
        await person.click(action === 'Send' ? send() : await reach(person, 'Queue'))
        await waitFor(() => expect(read).toHaveBeenCalledTimes(1))
        const actionId = host.kept(SESSION).submittedActionId
        expect(actionId).toBeTruthy()
        const field = () => screen.getByRole('textbox', { name: 'Message this session' })
        const during = change === 'a local edit during refresh' || change === 'a native edit during refresh'
        const edited = change === 'an edit' || change === 'a native edit during refresh'
        const kept = port.draftCreate.bind(port)
        const saved = vi.spyOn(port, 'draftCreate')
        let resume = () => {}
        const gate = new Promise<void>((resolve) => { resume = resolve })
        if (during) {
          saved.mockRejectedValueOnce(new Error('No first read')).mockImplementationOnce(async (...args) => {
            await gate
            return kept(...args)
          })
        }
        controls.readReceiptsAs('applied')
        act(() => { document.dispatchEvent(new Event('visibilitychange')) })
        if (during) {
          await waitFor(() => expect(saved).toHaveBeenCalledTimes(2), { timeout: 6000 })
          await person.type(field(), ' later')
          expect(send()).toBeDisabled()
          if (edited) host.setText(SESSION, 'from another screen')
          await act(async () => { resume(); await gate })
        }
        if (change === 'a native edit during refresh') {
          await waitFor(() => expect(send()).toBeEnabled())
        } else {
          await waitFor(() => expect(check()).toBeEnabled(), { timeout: 6000 })
          expect(send()).toBeDisabled()
        }
        const text = during ? 'then read the file later' : 'then read the file'
        expect(field()).toHaveValue(text)
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        if (change === 'an edit') host.setText(SESSION, 'later text')
        await openRow(person)
        await waitFor(() => expect(field()).toHaveValue(text))
        expect(host.kept(SESSION).submittedActionId).toBe(edited ? null : actionId)
        const ready = () => ({
          send: !send().hasAttribute('disabled'),
          check: screen.queryByRole('button', { name: 'Check draft files' })?.hasAttribute('disabled') === false
        })
        await waitFor(() => expect(Object.values(ready()).some(Boolean)).toBe(true))
        const newerNote = change === 'a native edit during refresh'
        expect(ready()).toEqual({ send: newerNote, check: !newerNote })
        if (!edited) {
          if (during) {
            vi.spyOn(port, 'draftRead').mockRejectedValueOnce(new Error('Read failed'))
            await person.click(check())
            expect(await screen.findByText('Could not check the draft files.')).toBeVisible()
            expect(send()).toBeDisabled()
          }
          await person.click(check())
          expect(await screen.findByRole('dialog', { name: 'Review draft files' })).toHaveTextContent('report.pdf')
        }
        expect(controls.submissions).toBe(1)
        expect(end).not.toHaveBeenCalled()
      }, 30000)
    }

    it(`${action} keeps an edit during delivery and only the later file after the host applies the prompt`, async () => {
      const { controls, person, port, drafts, uploads } = await withFileAndText()
      const host = controls.pairedUploads
      const original = host.kept(SESSION).draftId
      const field = screen.getByRole('textbox', { name: 'Message this session' })
      const sent = drafts.draft(SESSION).attachments[0]
      const pending = controls.holdMutation()
      await person.click(action === 'Send' ? screen.getByRole('button', { name: 'Send' }) : await reach(person, 'Queue'))
      await waitFor(() => expect(pending.count).toBe(1))
      expect(host.textOf(SESSION)).toBe('then read the file')
      await person.clear(field)
      await person.type(field, 'the next note')
      await pick(person, 'later.pdf', 17)
      const later = await started(controls, 2)
      act(() => { host.finish(later) })
      await waitFor(() => expect(uploads.snapshot().get(later)?.phase.kind).toBe('adding'))
      act(() => { pending.release() })
      await waitFor(() => expect(uploads.snapshot().get(later)?.phase.kind).toBe('bound'))
      await waitFor(() => expect(uploads.snapshot().has(sent.localId)).toBe(false))
      await act(async () => { await drafts.settled() })
      const id = uploads.snapshot().get(later)?.handle?.transfer_id
      expect(id).toEqual(expect.any(String))
      expect(host.kept(SESSION).draftId).not.toBe(original)
      expect(drafts.draft(SESSION).attachments.map(file => file.transferId), 'the applied prompt released its file').toEqual([id])
      const check = () => {
        expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue('the next note')
        expect(screen.queryAllByTestId('m-upload')).toHaveLength(1)
        expect(lineOfFile('later.pdf').getByTestId('upload-line')).toHaveTextContent('Added to this draft')
        expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
        expect(controls.drafts.all().map(d => [d.text, d.attachments.map(file => file.transfer_id)])).toEqual([['the next note', [id]]])
      }
      await waitFor(check)
      cleanup()
      const reopened = await mountPhone(port, 'ios')
      await waitFor(() => expect(reopened.uploads.ready(SESSION)).toBe(true))
      await act(async () => { await reopened.drafts.settled() })
      await waitFor(check)
      expect(controls.promptParams).toHaveLength(action === 'Send' ? 1 : 0)
      expect(controls.queuedParams).toHaveLength(action === 'Queue' ? 1 : 0)
      expect(controls.submissions).toBe(1)
    }, 20000)

    for (const final of ['applied', 'refused', 'unknown', 'edited'] as const) {
      it(`keeps the paired note while ${action} awaits a receipt until ${final}`, async () => {
        const { controls, person, port, drafts } = await withFileAndText()
        const note = 'then read the file'
        const field = screen.getByRole('textbox', { name: 'Message this session' })
        const selected = drafts.draft(SESSION).attachments[0].transferId
        const current = controls.pairedUploads.kept(SESSION)
        const edit = vi.spyOn(port, 'draftSetText')
        const submit = vi.spyOn(port, 'composerSubmit')
        const queue = vi.spyOn(port, 'composerQueue')
        const first = action === 'Send' ? submit : queue
        const waiting = controls.holdSendsAsReceived()
        let resume = () => {}
        const gate = new Promise<void>((resolve) => { resume = resolve })
        const actionRead = port.actionRead.bind(port)
        const read = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
          await gate
          controls.readReceiptsAs(final === 'edited' ? 'applied' : final)
          return actionRead(...args)
        })
        const send = () => screen.getByRole('button', { name: 'Send' })
        await person.click(action === 'Send' ? send() : await reach(person, 'Queue'))
        await waitFor(() => expect(read).toHaveBeenCalled())
        await drafts.settled()
        expect(send()).toBeDisabled()
        expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
        if (final === 'edited') await person.clear(field)
        if (final === 'edited') await person.type(field, 'later note')
        expect(controls.pairedUploads.kept(SESSION).submittedActionId).toBe(read.mock.calls[0][0].action_id)
        await act(async () => { resume(); await gate })
        await drafts.settled()
        const expected = final === 'edited' ? 'later note' : final === 'applied' ? '' : note
        await waitFor(() => expect(field).toHaveValue(expected))
        await drafts.settled()
        expect(controls.drafts.all().map(d => d.text)).toEqual(expected ? [expected] : [])
        expect(first).toHaveBeenCalledTimes(1)
        expect(edit).toHaveBeenCalledTimes(1)
        if (final === 'refused' || final === 'unknown') {
          expect(controls.drafts.all()[0]?.attachments.map(file => file.transfer_id)).toEqual([selected])
          expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
        } else {
          expect(screen.queryAllByTestId('m-upload')).toHaveLength(0)
        }
        if (final === 'unknown') {
          waiting.settle()
          await person.click(await screen.findByTestId('composer-send-anyway'))
          await waitFor(() => expect(edit).toHaveBeenCalledTimes(2))
          expect(edit.mock.calls[1]?.[2]).toEqual({
            text: note, expected: { draftId: current.draftId, revision: '3', transferIds: [selected] }
          })
        }
      }, 15000)
    }
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const outcome of ['retry', 'read error', 'applied', 'refused', 'rejected', 'edited', 'thrown'] as const) {
      it(`keeps the paired note and files together on an unknown ${action} with ${outcome}`, async () => {
        const { controls, person, port, drafts } = await withFileAndText()
        const note = 'then read the file'
        const field = screen.getByRole('textbox', { name: 'Message this session' })
        const host = controls.pairedUploads
        const selected = drafts.draft(SESSION).attachments[0].transferId
        const saved = host.kept(SESSION)
        const edit = vi.spyOn(port, 'draftSetText')
        const submit = vi.spyOn(port, 'composerSubmit')
        const queue = vi.spyOn(port, 'composerQueue')
        const first = action === 'Send' ? submit : queue
        const changed = outcome === 'edited'
        let state: Receipt['state'] = 'unknown'
        const actionRead = port.actionRead.bind(port)
        const receipt = vi.spyOn(port, 'actionRead').mockImplementation(async (...args) => {
          controls.readReceiptsAs(state)
          return actionRead(...args)
        })
        const button = action === 'Send' ? screen.getByRole('button', { name: 'Send' }) : await reach(person, 'Queue')
        const release = () => screen.findByRole('button', { name: 'I checked; send anyway' })
        const held = controls.holdMutation()
        if (outcome === 'thrown') first.mockRejectedValueOnce(receivedFailure({
          code: 'OUTCOME_UNKNOWN', retry: 'outcome_unknown', user_action: 'none', message: 'the answer was lost'
        }))
        else controls.leaveNextSendUnconfirmed()
        await person.click(button)
        await waitFor(() => expect(first).toHaveBeenCalledTimes(1))
        if (changed) await person.type(field, ' again')
        act(() => { held.release() })
        if (outcome === 'thrown') {
          await waitFor(() => expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled())
          await drafts.settled()
          expect(field).toHaveValue(note)
          expect(drafts.draft(SESSION).attachments.map(file => file.transferId)).toEqual([selected])
          expect(controls.drafts.all().map(d => d.text)).toEqual([note])
          expect(controls.drafts.all().every(d => d.attachments[0]?.transfer_id === selected)).toBe(true)
          expect(edit).toHaveBeenCalledTimes(1)
          expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
          return
        }
        const retry = await release()
        await waitFor(() => expect(receipt).toHaveBeenCalled())
        await drafts.settled()
        const current = changed ? note + ' again' : note
        expect(field).toHaveValue(current)
        expect(drafts.draft(SESSION).attachments.map(file => file.transferId)).toEqual([selected])
        expect(controls.drafts.all().map(d => d.text).sort()).toEqual(changed ? [note, current] : [note])
        expect(controls.drafts.all().every(d => d.attachments[0]?.transfer_id === selected)).toBe(true)
        expect(edit).toHaveBeenCalledTimes(1)
        expect(retry).toBeEnabled()
        const id = host.kept(SESSION).submittedActionId
        expect(id).toBe(receipt.mock.calls[0]?.[0].action_id)
        const final = outcome === 'applied' || outcome === 'refused' || outcome === 'rejected'
        if (final) {
          state = outcome
          if (action === 'Queue') {
            act(() => { document.dispatchEvent(new Event('visibilitychange')) })
          } else await person.click(retry)
          await waitFor(() => expect(retry).not.toBeInTheDocument(), { timeout: 6000 })
          await drafts.settled()
          expect(edit).toHaveBeenCalledTimes(1)
          await waitFor(() => expect(field).toHaveValue(outcome === 'applied' ? '' : note))
          await drafts.settled()
          expect(controls.drafts.all().map(d => d.text)).toEqual(outcome === 'applied' ? [] : [note])
          expect(screen.queryAllByTestId('m-upload')).toHaveLength(outcome === 'applied' ? 0 : 1)
          return
        }
        if (outcome === 'read error') {
          receipt.mockRejectedValueOnce(new Error('receipt unavailable'))
          await person.click(retry)
          expect(edit).toHaveBeenCalledTimes(1)
          expect(controls.submissions).toBe(1)
          expect(field).toHaveValue(current)
          expect(screen.queryByTestId('composer-send-anyway')).toBeNull()
          await person.click(screen.getByRole('button', { name: 'Check again' }))
          await person.click(await release())
        } else await person.click(retry)
        await waitFor(() => expect(edit).toHaveBeenCalledTimes(2))
        expect(edit.mock.calls[1]?.[2]).toEqual({
          text: current, expected: { draftId: saved.draftId, revision: '3', transferIds: [selected] }
        })
        await waitFor(() => expect(submit).toHaveBeenCalledTimes(action === 'Send' ? 2 : 1))
        expect(submit.mock.calls.at(-1)?.[0]).toMatchObject({
          draft_id: saved.draftId, text: null, expected: { revision: '4', transferIds: [selected] }
        })
        if (action === 'Send') expect(submit.mock.calls.at(-1)?.[2]).toEqual({ action_id: id, revision: '1' })
        expect(host.texts.map(entry => entry.text)).toEqual([note, current])
      }, 15000)
    }
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const outcome of ['applied', 'unconfirmed'] as const) {
      it(`waits for the ${outcome} ${action} answer before binding a newly picked file`, async () => {
        const { controls, person, port, uploads } = await withFileAndText()
        const before = controls.pairedUploads.kept(SESSION)
        expect(before.attachments).toHaveLength(1)
        const edit = vi.spyOn(port, 'draftSetText')
        const read = vi.spyOn(port, 'draftCreate')
        const submit = vi.spyOn(port, 'composerSubmit')
        const queue = vi.spyOn(port, 'composerQueue')
        const prompt = action === 'Send' ? submit : queue
        const bind = vi.spyOn(port, 'draftAddAttachment')
        const pending = controls.holdMutation()
        if (outcome === 'unconfirmed') controls.leaveNextSendUnconfirmed()
        const button = action === 'Send' ? screen.getByRole('button', { name: /^Send/ }) : await reach(person, 'Queue')
        await person.click(button)
        await waitFor(() => expect(pending.count).toBe(1))
        expect(prompt).toHaveBeenCalledTimes(1)
        expect(prompt.mock.calls[0][0]).toMatchObject({ draft_id: before.draftId, text: null })
        expect(edit.mock.invocationCallOrder[0]).toBeLessThan(read.mock.invocationCallOrder[0])
        expect(read.mock.invocationCallOrder[0]).toBeLessThan(prompt.mock.invocationCallOrder[0])
        await pick(person, 'later.pdf', 17)
        const key = await started(controls, 2)
        act(() => { controls.pairedUploads.finish(key) })
        await waitFor(() => expect(['adding', 'bound']).toContain(uploads.snapshot().get(key)?.phase.kind))
        // Let a bind that bypassed the session turn reach the scripted port before the answer.
        await act(async () => { await new Promise<void>(done => setTimeout(done, 0)) })
        const waiting = { calls: bind.mock.calls.length, phase: uploads.snapshot().get(key)?.phase.kind }
        act(() => { pending.release() })
        await waitFor(() => expect(bind).toHaveBeenCalledTimes(1))
        await waitFor(() => expect(uploads.snapshot().get(key)?.phase.kind).toBe('bound'))
        expect(controls.promptParams).toHaveLength(action === 'Send' ? 1 : 0)
        expect(controls.queuedParams).toHaveLength(action === 'Queue' ? 1 : 0)
        expect(waiting, 'the later file must wait for the prompt answer').toEqual({ calls: 0, phase: 'adding' })
        const kept = controls.pairedUploads.kept(SESSION)
        expect(kept.draftId === before.draftId).toBe(outcome === 'unconfirmed')
        const later = uploads.snapshot().get(key)?.handle
        expect(later?.transfer_id).toEqual(expect.any(String))
        const last = { handle: { transfer_id: later?.transfer_id } }
        expect(kept.attachments).toMatchObject(outcome === 'unconfirmed' ? [before.attachments[0], last] : [last])
      })
    }
  }

  it('names the draft the application keeps, with no text of its own, and the files go with it', async () => {
    const { controls, person, port } = await withFileAndText()
    const queued = vi.spyOn(port, 'composerQueue')
    // An account signs in and the page has read it: what the page asks for an account carries its mark.
    const status = vi.spyOn(port, 'accountStatus')
    controls.account.set(signedIn('aa'))
    await waitFor(() => {
      expect(status).toHaveBeenCalled()
    })
    await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))

    await person.click(await reach(person, 'Queue'))

    await waitFor(() => {
      expect(controls.queuedParams).toHaveLength(1)
    })
    // The text is set on the draft first; the queued prompt names that draft and carries no text.
    expect(controls.pairedUploads.texts).toEqual([{ sessionId: SESSION, text: 'then read the file' }])
    expect(controls.queuedParams[0]).toMatchObject({ text: null })
    expect(controls.queuedParams[0]?.draft_id).toEqual(expect.any(String))
    expect(controls.promptParams).toHaveLength(0)
    // It is made under the opening of the session, so the host knows which one it is made under, and
    // under the mark of the account the person pressed it as.
    expect(queued.mock.calls[0]?.[1]).toEqual(expect.any(String))
    expect(queued.mock.calls[0]?.[2]).toBe('aa')
    // The host took it as applied: the files are the session's now, and the composer is clear.
    await waitFor(() => {
      expect(screen.queryByTestId('m-upload')).toBeNull()
    })
    expect(controls.pairedUploads.textOf(SESSION)).toBeNull()
    expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue('')
  })

  it('leaves the files bound to the draft and the text where it is when the host refuses it', async () => {
    const { controls, person, port } = await withFileAndText()
    vi.spyOn(port, 'composerQueue').mockRejectedValue(
      receivedFailure({ code: 'DRAFT_CONFLICT', message: 'The conversation moved on.', user_action: 'none', retry: 'no_retry' })
    )

    await person.click(await reach(person, 'Queue'))

    expect(await screen.findByText('Refused by the host')).toBeInTheDocument()
    expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue('then read the file')
    expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
    expect(controls.pairedUploads.ended).toEqual([])
  })

  for (const action of ['Send', 'Queue'] as const) {
    for (const state of ['uncertain edit', 'missing host draft'] as const) {
      it(`${action} keeps the local text after a draft edit fails (${state})`, async () => {
        const { controls, person, drafts, port, uploads } = await withFileAndText()
        const text = 'then read the file'
        const host = controls.pairedUploads
        const edit = vi.spyOn(port, 'draftSetText').mockImplementationOnce(() => {
          if (state === 'uncertain edit') {
            const read = host.kept.bind(host)
            vi.spyOn(host, 'kept').mockImplementation((id) => ({ ...read(id), revision: null }))
            return Promise.reject(receivedFailure({
              code: 'OUTCOME_UNKNOWN', message: 'the edit answer was lost', retry: 'outcome_unknown', user_action: 'none'
            }))
          }
          host.sent(SESSION)
          return Promise.reject(receivedFailure({
            code: 'PERMISSION_DENIED', message: words.DRAFT_GONE_FOR_TEXT, retry: 'configuration_change', user_action: 'none'
          }))
        })
        const refresh = vi.spyOn(uploads, 'reconcile')
        const submit = vi.spyOn(port, 'composerSubmit')
        const queue = vi.spyOn(port, 'composerQueue')
        const button = action === 'Send' ? screen.getByRole('button', { name: /^Send/ }) : await reach(person, 'Queue')
        await person.click(button)
        await waitFor(() => expect(edit).toHaveBeenCalledTimes(1))
        await act(async () => { await drafts.settled() })
        const field = screen.getByLabelText('Message this session')
        const info = {
          action, state, refresh: refresh.mock.calls.length, submit: submit.mock.calls.length,
          queue: queue.mock.calls.length, copies: controls.drafts.all().filter((copy) => copy.text === text).length,
          unknown: screen.queryByText('Outcome unknown') !== null,
          supersede: screen.queryByTestId('composer-send-anyway') !== null,
          review: screen.queryByRole('dialog', { name: 'Check files' }) !== null,
          clear: screen.queryByRole('button', { name: /^Clear draft files/ }) !== null,
          text: field.getAttribute('value') ?? field.textContent
        }
        expect(submit).not.toHaveBeenCalled()
        expect(queue).not.toHaveBeenCalled()
        expect(host.ended).toEqual([])
        expect(field).toHaveValue(text)
        expect(info).toMatchObject({
          refresh: 1, copies: 1, supersede: false, unknown: false,
          clear: state === 'uncertain edit', review: state === 'missing host draft'
        })
      })
    }
  }

  for (const outcome of ['receipt conflict', 'uncertain refusal', 'lost answer'] as const) {
    it(`keeps the original receipt handling for a named prompt with a ${outcome}`, async () => {
      const { controls, person, port, uploads } = await withFileAndText()
      const read = vi.spyOn(uploads, 'reconcile')
      const queue = vi.spyOn(port, 'composerQueue')
      if (outcome === 'lost answer') {
        queue.mockResolvedValueOnce({
          value: null, receipt: null, action_id: '00000000-0000-4000-8000-000000000031', answer_lost: true
        })
      } else {
        const conflict = outcome === 'receipt conflict'
        queue.mockRejectedValueOnce(receivedFailure({
          code: 'DRAFT_CONFLICT',
          message: conflict
            ? 'the uncertain outcome of this subject is action 00000000-0000-4000-8000-000000000032'
            : 'the draft changed after it was confirmed',
          retry: conflict ? 'no_retry' : 'outcome_unknown', user_action: 'none'
        }))
      }
      await person.click(await reach(person, 'Queue'))
      const status = outcome === 'receipt conflict' ? 'Refused by the host' : 'Outcome unknown'
      expect(await screen.findByText(status)).toBeInTheDocument()
      expect(queue).toHaveBeenCalledTimes(1)
      // A lost answer leaves the device's record of the draft naming the prompt's action, so the page reads
      // the kept draft once. The two failures settle that record in native code and leave nothing to read.
      expect(read).toHaveBeenCalledTimes(outcome === 'lost answer' ? 1 : 0)
      await waitFor(() => expect(uploads.ready(SESSION)).toBe(true))
      expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
      expect(controls.pairedUploads.kept(SESSION).attachments).toHaveLength(1)
      expect(controls.pairedUploads.ended).toEqual([])
    })
  }

  it('leaves the files bound to the draft when nobody knows what became of it', async () => {
    const { controls, person } = await withFileAndText()
    controls.leaveNextSendUnconfirmed()

    await person.click(await reach(person, 'Queue'))

    expect(await screen.findByText('Outcome unknown')).toBeInTheDocument()
    expect(controls.pairedUploads.kept(SESSION)).toMatchObject({
      draftId: controls.queuedParams[0]?.draft_id, revision: '3', made: true
    })
    // The application still holds the draft with its text, and the file is still bound to it.
    expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
    expect(controls.pairedUploads.ended).toEqual([])
  })
})

describe('a file restored during an inline claim', () => {
  for (const action of ['Send', 'Queue'] as const) {
    for (const change of ['unchanged', 'edited', 'other window'] as const) {
      it(`${action} keeps the note once after a refused inline claim (${change})`, async () => {
        const { port, controls } = fakeHost()
        controls.reachAsPhone({ rights: [...RIGHTS] })
        const host = controls.pairedUploads
        const key = '8a7b6c50-22bb-4c3d-8e4f-000000000813'
        const pending = host.send({ name: 'restored.pdf', bytes: new Uint8Array([1]) }, SESSION, key)
        host.finish(key)
        const file = await pending
        host.keep(SESSION, file)
        host.leave([])

        let restore = () => {}
        const first = new Promise<void>((resolve) => { restore = resolve })
        const read = port.draftCreate.bind(port)
        const opening = vi.spyOn(port, 'draftCreate').mockImplementationOnce(async (...args) => {
          const reply = await read(...args)
          await first
          return reply
        })
        const { person, drafts } = await mountPhone(port, 'ios')
        await waitFor(() => expect(opening).toHaveBeenCalledTimes(1))
        const note = 'keep this note'
        const field = screen.getByRole('textbox', { name: 'Message this session' })
        await person.type(field, note)
        await drafts.settled()
        expect(controls.drafts.all()).toHaveLength(1)
        expect(drafts.draft(SESSION).attachments).toEqual([])

        let resume = () => {}
        const claim = new Promise<void>((resolve) => { resume = resolve })
        let held = false
        const write = port.deviceDraftSave.bind(port)
        const save = vi.spyOn(port, 'deviceDraftSave').mockImplementationOnce(async (request) => {
          const answer = await write(request)
          held = true
          await claim
          return answer
        })
        const refusal = receivedFailure({
          code: 'PERMISSION_DENIED', message: 'The prompt was refused.', retry: 'no_retry', user_action: 'none'
        })
        const send = vi.spyOn(port, 'composerSubmit').mockRejectedValueOnce(refusal)
        const queue = vi.spyOn(port, 'composerQueue').mockRejectedValueOnce(refusal)
        const edit = vi.spyOn(port, 'draftSetText')
        const add = vi.spyOn(port, 'draftAddAttachment')
        try {
          const button = action === 'Send' ? screen.getByRole('button', { name: /^Send/ }) : await reach(person, 'Queue')
          await person.click(button)
          await waitFor(() => expect(held).toBe(true))
          expect(save.mock.calls[0][0]).toMatchObject({ text: note, attachments: [] })
          await act(async () => {
            restore()
            await first
          })
          await waitFor(() => expect(drafts.draft(SESSION).attachments.map((a) => a.transferId)).toEqual([file.transfer_id]))
          if (change === 'edited') await person.type(field, ' too')
          if (change === 'other window') {
            const claimed = controls.drafts.all()[0]
            await write({
              ...save.mock.calls[0][0], id: claimed.id, expectedRevision: claimed.revision, text: 'another note'
            })
          }
          expect(send).not.toHaveBeenCalled()
          expect(queue).not.toHaveBeenCalled()
        } finally {
          restore()
          await act(async () => {
            resume()
            await claim
          })
        }
        const chosen = action === 'Send' ? send : queue
        await waitFor(() => expect(chosen).toHaveBeenCalledTimes(1))
        await act(async () => { await drafts.settled() })
        expect(chosen.mock.calls[0][0]).toMatchObject({ text: note, draft_id: null })
        expect(chosen.mock.calls[0][0].expected).toBeUndefined()
        expect(action === 'Send' ? queue : send).not.toHaveBeenCalled()
        expect(edit).not.toHaveBeenCalled()
        expect(add).not.toHaveBeenCalled()
        expect(host.ended).toEqual([])
        const expected = change === 'edited' ? note + ' too' : note
        expect(field).toHaveValue(expected)
        const saved = () => controls.drafts.all().map((d) => [d.text, d.attachments.map((a) => a.transfer_id)])
        const records = [[expected, [file.transfer_id]]]
        if (change === 'edited') records.push([note, []])
        if (change === 'other window') records.push(['another note', []])
        expect(saved()).toEqual(expect.arrayContaining(records))
        expect(saved()).toHaveLength(records.length)
        cleanup()
        const reopened = await mountPhone(port, 'ios')
        await waitFor(() => expect(reopened.drafts.draft(SESSION).attachments.map((a) => a.transferId)).toEqual([file.transfer_id]))
        await act(async () => { await reopened.drafts.settled() })
        expect(saved()).toEqual(expect.arrayContaining(records))
        expect(saved()).toHaveLength(records.length)
        expect(chosen).toHaveBeenCalledTimes(1)
      })
    }
  }
})

describe('a paired file bound while the phone replaces its window', () => {
  async function replaceWindow(timing: 'before the read' | 'after the read' | 'during the write' | 'after confirmation') {
    const { controls, port, person, drafts } = await open()
    const uploads = controls.pairedUploads
    const firstOpening = controls.standings.tokenOf(SESSION)
    expect(firstOpening).toEqual(expect.any(String))
    await pick(person, 'shown.pdf')
    const first = await started(controls)
    act(() => {
      uploads.finish(first)
    })
    await waitFor(() => {
      expect(line()).toBe('Added to this draft')
    })
    await drafts.settled()
    const shown = drafts.draft(SESSION).attachments[0]?.handle
    if (!shown) throw new Error('missing first upload')
    const initial = uploads.kept(SESSION)
    expect(initial.revision).toBe('2')

    // The old page goes away before the second bind answers. The device still owns the command.
    const sent = vi.spyOn(port, 'attachmentUploadBytes')
    const bind = port.draftAddAttachment.bind(port)
    const pending = vi.spyOn(port, 'draftAddAttachment').mockImplementationOnce(() => new Promise<never>(() => {}))
    await pick(person, 'later.pdf')
    const second = await started(controls, 2)
    act(() => {
      uploads.finish(second)
    })
    await waitFor(() => {
      expect(pending).toHaveBeenCalledTimes(1)
    })
    const request = pending.mock.calls[0]
    const published = sent.mock.results[0]
    if (!request || published?.type !== 'return') throw new Error('missing second upload')
    const handle = await published.value
    expect(handle.original_file_name).toBe('later.pdf')
    await drafts.settled()
    cleanup()
    pending.mockRestore()
    expect(controls.standings.leaves).toContainEqual({ sessionId: SESSION, opening: firstOpening })
    uploads.leave([{
      key: second, sessionId: SESSION, state: 'published', fileName: handle.original_file_name,
      byteLen: Number(handle.byte_len), acknowledgedChunks: 1, chunks: 1, stage: 'published', handle, said: null
    }])
    const finish = async () => {
      const confirmed = await bind(...request)
      expect(confirmed.value).toMatchObject({ draftId: initial.draftId, revision: timing === 'after confirmation' ? '4' : '3' })
      uploads.leave([])
    }
    if (timing === 'before the read') await finish()
    // Native code keeps the old files with a null revision while the bind awaits the host.
    const create = port.draftCreate.bind(port)
    const read = vi.spyOn(port, 'draftCreate')
    if (timing === 'during the write') {
      read.mockImplementationOnce(async (...args) => {
        const reply = await create(...args)
        return { ...reply, value: { ...(reply.value as object), revision: null } }
      })
    }
    const current = await mountPhone(port, 'ios')
    const opening = controls.standings.tokenOf(SESSION)
    expect(opening).toEqual(expect.any(String))
    expect(opening).not.toBe(firstOpening)
    expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
    expect(controls.standings.opens.at(-1)).toMatchObject({ sessionId: SESSION, grantId: null, opening })
    await waitFor(() => {
      expect(screen.getAllByTestId('m-upload')).toHaveLength(2)
    })
    expect(read).toHaveBeenCalledTimes(1)
    const revision = timing === 'during the write' ? null : timing === 'before the read' ? '3' : '2'
    await expect(read.mock.results[0]?.value).resolves.toMatchObject({ value: { draftId: initial.draftId, revision } })
    expect(lineOfFile('shown.pdf').getByTestId('upload-line')).toHaveTextContent(
      timing === 'during the write' ? 'Draft status unknown' : 'Added to this draft'
    )
    if (timing !== 'before the read') {
      expect(lineOfFile('later.pdf').getByTestId('upload-line')).toHaveTextContent('Not added to a draft yet')
      if (timing !== 'after confirmation') await finish()
    }
    const ids = [shown.transfer_id, handle.transfer_id]
    expect(uploads.kept(SESSION).attachments).toMatchObject(ids.slice(0, timing === 'after confirmation' ? 1 : 2).map((transfer_id) => ({ handle: { transfer_id } })))
    return { ...current, controls, port, opening, ids, draftId: initial.draftId, finish, create }
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const whileHeld of ['return', 'add', 'stay'] as const) {
      it(`${action} keeps one stored copy while the draft save is pending (${whileHeld})`, async () => {
        const { person, drafts, controls, port, opening, ids } = await replaceWindow('after the read')
        const message = 'Only this draft'
        const field = () => screen.getByRole('textbox', { name: 'Message this session' })
        const files = () => drafts.draft(SESSION).attachments.map(f => f.name)
        const copies = () => controls.drafts.all().filter(r => r.text === message)
        await person.type(field(), message)
        await drafts.settled()
        expect(files()).toEqual(['shown.pdf'])
        expect(copies()).toHaveLength(1)
        const write = port.deviceDraftSave.bind(port)
        let resume = () => {}
        const gate = new Promise<void>(resolve => { resume = resolve })
        let blocked = false
        const claim = vi.spyOn(port, 'deviceDraftSave').mockImplementationOnce(async request => {
          const result = await write(request)
          blocked = true
          await gate
          return result
        })
        const edit = vi.spyOn(port, 'draftSetText')
        const add = vi.spyOn(port, 'draftAddAttachment')
        const button = action === 'Send' ? screen.getByRole('button', { name: /^Send/ }) : await reach(person, 'Queue')
        await person.click(button)
        await waitFor(() => expect(blocked).toBe(true))
        expect(claim.mock.calls[0][0].text).toBe(message)
        expect(edit).not.toHaveBeenCalled()
        let enabled = false
        let during: string[]
        try {
          if (whileHeld === 'return') {
            await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
            await openRow(person)
            expect(controls.standings.tokenOf(SESSION)).not.toBe(opening)
            await screen.findByRole('textbox', { name: 'Message this session' })
          }
          if (whileHeld === 'add') {
            const attach = screen.queryByRole('button', { name: 'Add to draft' })
            enabled = attach instanceof HTMLButtonElement && !attach.disabled
            if (attach) await person.click(attach)
          }
          await act(async () => { await new Promise<void>(done => setTimeout(done, 0)) })
          during = files()
          expect(controls.promptParams).toEqual([])
          expect(controls.queuedParams).toEqual([])
          expect(edit).not.toHaveBeenCalled()
        } finally {
          await act(async () => {
            resume()
            await gate
          })
        }
        await drafts.settled()
        await act(async () => { await new Promise<void>(done => setTimeout(done, 0)) })
        await drafts.settled()
        const observation = {
          action, whileHeld, during, enabled, sameOpening: controls.standings.tokenOf(SESSION) === opening,
          after: files(), copies: copies().map(r => ({ id: r.id, files: r.attachments.map(f => f.transfer_id) })),
          edits: edit.mock.calls.length, added: add.mock.calls.length,
          submits: controls.promptParams.length, queues: controls.queuedParams.length, field: drafts.draft(SESSION).text
        }
        expect.soft(observation.submits + observation.queues, 'no unconfirmed send').toBe(0)
        expect.soft(observation.field).toBe(message)
        expect.soft(observation.copies, 'the message is stored once').toHaveLength(1)
        if (whileHeld === 'return') expect.soft(observation.edits, 'no edit under the replaced opening').toBe(0)
        if (whileHeld === 'add') expect.soft(observation.enabled, 'Add waits for the claim').toBe(false)
        expect(observation.during).toEqual(['shown.pdf'])
        expect(observation.after).toEqual(['shown.pdf', 'later.pdf'])
        expect(observation.copies[0]?.files).toEqual(ids)
        expect(drafts.draft(SESSION).attachments.map(file => file.transferId)).toEqual(ids)
        expect(controls.pairedUploads.kept(SESSION).attachments).toMatchObject(ids.map(transfer_id => ({ handle: { transfer_id } })))
      })
    }
  }

  it('does not end an unseen draft from Remove while the post-edit read waits', async () => {
    const { controls, drafts, port, person, finish: bind } = await replaceWindow('after confirmation')
    const field = screen.getByRole('textbox', { name: 'Message this session' })
    await person.type(field, 'keep my message')
    await drafts.settled()
    const read = vi.spyOn(port, 'draftCreate')
    const before = read.mock.calls.length
    let finish: () => void = () => undefined
    const held = new Promise<void>((resolve) => {
      finish = resolve
    })
    read.mockImplementationOnce(async () => {
      await bind()
      const value = controls.pairedUploads.kept(SESSION)
      await held
      return { value, receipt: null, action_id: null, answer_lost: false }
    })
    const end = vi.spyOn(port, 'draftEnd')
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(read.mock.calls.length).toBeGreaterThan(before)
    })
    const remove = screen.getByRole('button', { name: /^Remove shown.pdf/ })
    expect(remove).toBeDisabled()
    await person.click(remove)
    await act(async () => {
      finish()
      await held
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /^Send/ })).toBeEnabled()
    })
    await drafts.settled()
    expect(end).not.toHaveBeenCalled()
    expect(controls.promptParams).toEqual([])
    expect(controls.queuedParams).toEqual([])
    expect(controls.pairedUploads.kept(SESSION).attachments).toHaveLength(2)
    expect(screen.getAllByText('Added to this draft')).toHaveLength(2)
    expect(field).toHaveValue('keep my message')
    expect(controls.drafts.all()).toMatchObject([{ text: 'keep my message' }])
    const confirmed = screen.getByRole('button', { name: 'Remove shown.pdf and the other files kept with this draft' })
    expect(confirmed).toBeEnabled()
    await person.click(confirmed)
    await waitFor(() => {
      expect(screen.queryByTestId('m-upload')).toBeNull()
    })
    expect(end).toHaveBeenCalledTimes(1)
    expect(controls.pairedUploads.ended).toEqual([SESSION])
    expect(field).toHaveValue('keep my message')
  })

  for (const change of [
    'draft ID', 'revision', 'unknown revision', 'text', 'duplicate',
    'incomplete', 'lost answer', 'both revisions unknown', 'both IDs empty'
  ] as const) {
    it(`stops a named prompt on a mismatched ${change} and keeps one copy of the text`, async () => {
      const { person, drafts, controls, port } = await replaceWindow('before the read')
      const field = screen.getByRole('textbox', { name: 'Message this session' })
      await person.type(field, 'keep this once')
      await drafts.settled()
      const stored = drafts.draft(SESSION).stored?.id
      expect(stored).toEqual(expect.any(String))
      if (change === 'text') {
        const edit = port.draftSetText.bind(port)
        vi.spyOn(port, 'draftSetText').mockImplementationOnce(async (...args) => ({
          ...(await edit(...args)), text: 'different'
        }))
      } else {
        const kept = controls.pairedUploads.kept(SESSION)
        const value = { ...kept, revision: '4' as string | null }
        if (change === 'draft ID') value.draftId = '00000000-0000-4000-8000-000000000099'
        if (change === 'revision') value.revision = '5'
        if (change === 'both revisions unknown' || change === 'both IDs empty') {
          const edit = port.draftSetText.bind(port)
          const key = change === 'both revisions unknown' ? 'revision' : 'draftId'
          value[key] = change === 'both revisions unknown' ? null : ''
          vi.spyOn(port, 'draftSetText').mockImplementationOnce(async (...args) => {
            const answer = await edit(...args)
            // Malformed native data can cross the boundary despite the static port type.
            Reflect.set(answer, key, value[key])
            return answer
          })
        }
        if (change === 'unknown revision') value.revision = null
        if (change === 'duplicate') value.attachments = [kept.attachments[0], kept.attachments[0]]
        if (change === 'incomplete') value.attachments = [kept.attachments[0], { handle: {} }]
        vi.spyOn(port, 'draftCreate').mockResolvedValueOnce({
          value, action_id: null, receipt: null, answer_lost: change === 'lost answer'
        })
      }
      await person.click(screen.getByRole('button', { name: /^Send/ }))
      await waitFor(() => {
        expect(controls.pairedUploads.texts).toHaveLength(1)
        expect(screen.getByRole('button', { name: /^Send/ })).toBeEnabled()
      })
      await drafts.settled()
      expect(controls.promptParams).toEqual([])
      expect(controls.queuedParams).toEqual([])
      expect(controls.pairedUploads.ended).toEqual([])
      expect(field).toHaveValue('keep this once')
      expect(controls.drafts.all()).toMatchObject([{ id: stored, text: 'keep this once' }])
    })
  }

  const reviewed = async (names: string[]) => {
    const dialog = await screen.findByRole('dialog', { name: 'Check files' })
    expect(within(dialog).getByText('The files changed. Check the draft and try again.')).toBeVisible()
    const list = within(dialog).getByRole('list', { name: 'Files on this draft' })
    expect(Array.from(list.querySelectorAll('bdi'), (file) => file.textContent)).toEqual(names)
    expect(within(dialog).queryByRole('button', { name: /^(Send|Queue)/ })).toBeNull()
    return within(dialog).getByRole('button', { name: 'Back to draft' })
  }

  const afterReview = async () => {
    await act(async () => {
      await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 50))
    })
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const timing of ['stable', 'same opening', 'different opening'] as const) {
      it(`checks the exact ${action} revision after confirmation in the ${timing} case`, async () => {
        const { person, drafts, controls, port, opening, ids, draftId, finish, create } = await replaceWindow('after confirmation')
        const field = () => screen.getByRole('textbox', { name: 'Message this session' })
        const text = 'fixture message'
        await person.type(field(), text)
        await drafts.settled()
        expect(drafts.draft(SESSION).attachments.map((file) => file.name)).toEqual(['shown.pdf'])
        expect(lineOfFile('later.pdf').getByTestId('upload-line')).toHaveTextContent('Not added to a draft yet')
        const submit = vi.spyOn(port, 'composerSubmit')
        const queue = vi.spyOn(port, 'composerQueue')
        const prompt = action === 'Send' ? submit : queue
        const other = action === 'Send' ? queue : submit
        const edit = vi.spyOn(port, 'draftSetText')
        let resume = () => {}
        const held = new Promise<void>((resolve) => { resume = resolve })
        let snapshot: unknown
        vi.spyOn(port, 'draftCreate').mockImplementationOnce(async (...args) => {
          // A later bind cannot change a copy that is already on its way to this window.
          const reply = structuredClone(await create(...args))
          snapshot = reply.value
          await held
          return reply
        })
        const button = action === 'Send' ? screen.getByRole('button', { name: /^Send/ }) : await reach(person, 'Queue')
        await person.click(button)
        await waitFor(() => expect(snapshot).toBeDefined())
        const expected = { draftId, revision: '2', transferIds: ids.slice(0, 1) }
        expect(edit.mock.calls[0]?.[2]).toEqual({ text, expected })
        await expect(edit.mock.results[0]?.value).resolves.toEqual({ draftId, revision: '3', text })
        const confirmed = { draftId, revision: '3', attachments: [{ handle: { transfer_id: ids[0] } }] }
        expect(snapshot).toMatchObject(confirmed)
        expect(prompt).not.toHaveBeenCalled()
        if (timing === 'different opening') {
          await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
          await openRow(person)
          expect(controls.standings.tokenOf(SESSION)).not.toBe(opening)
        }
        if (timing !== 'stable') await act(async () => { await finish() })
        const count = timing === 'stable' ? 1 : 2
        const current = { draftId, revision: count === 1 ? '3' : '4',
          attachments: ids.slice(0, count).map((transfer_id) => ({ handle: { transfer_id } })) }
        expect(controls.pairedUploads.kept(SESSION)).toMatchObject(current)
        expect(snapshot).toMatchObject(confirmed)
        await act(async () => { resume(); await held })
        if (timing === 'stable') {
          await waitFor(() => expect(controls.promptParams.length + controls.queuedParams.length).toBe(1))
        } else {
          if (timing === 'same opening') await reviewed(['shown.pdf', 'later.pdf'])
          else await waitFor(() => expect(screen.getAllByText('Added to this draft')).toHaveLength(2))
          await drafts.settled()
          expect(controls.promptParams).toEqual([])
          expect(controls.queuedParams).toEqual([])
          expect(controls.pairedUploads.kept(SESSION)).toMatchObject(current)
          expect(controls.drafts.all()).toMatchObject([{ text }])
          expect(controls.drafts.all()[0]?.attachments.map((file) => file.transfer_id)).toEqual(ids)
          expect(controls.pairedUploads.ended).toEqual([])
        }
        expect(edit).toHaveBeenCalledTimes(1)
        expect(other).not.toHaveBeenCalled()
        if (timing === 'different opening') {
          expect(prompt).not.toHaveBeenCalled()
          expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
        } else {
          expect(prompt).toHaveBeenCalledTimes(1)
          expect(prompt.mock.calls[0]?.[1]).toBe(opening)
          expect(prompt.mock.calls[0]?.[0]).toMatchObject({
            draft_id: draftId, text: null, expected: { ...expected, revision: '3' }
          })
        }
      })
    }

    for (const change of ['earlier edit', 'skipped revision', 'host refusal'] as const) {
      it(`withholds ${action} on ${change} without reporting a file change`, async () => {
        const { person, drafts, controls, port, ids, draftId } = await replaceWindow('before the read')
        const text = 'keep my text'
        const field = screen.getByRole('textbox', { name: 'Message this session' })
        await person.type(field, text)
        await drafts.settled()
        const host = controls.pairedUploads
        const edit = port.draftSetText.bind(port)
        const write = vi.spyOn(port, 'draftSetText')
        const submit = vi.spyOn(port, 'composerSubmit')
        const queue = vi.spyOn(port, 'composerQueue')
        const prompt = action === 'Send' ? submit : queue
        if (change === 'earlier edit') host.setText(SESSION, 'another window')
        if (change === 'skipped revision') {
          write.mockImplementationOnce(async (...args) => {
            await edit(...args)
            return host.setText(SESSION, text)
          })
        }
        if (change === 'host refusal') {
          prompt.mockRejectedValueOnce(receivedFailure({
            code: 'DRAFT_CONFLICT', message: 'DRAFT_CONFLICT: the draft changed after it was confirmed',
            retry: 'no_retry', user_action: 'none'
          }))
        }
        const button = action === 'Send' ? screen.getByRole('button', { name: /^Send/ }) : await reach(person, 'Queue')
        await person.click(button)
        expect(await screen.findByText('Check the draft and try again.')).toBeInTheDocument()
        await drafts.settled()
        expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
        expect(write).toHaveBeenCalledTimes(1)
        expect(write.mock.calls[0]?.[2]).toEqual({ text, expected: { draftId, revision: '3', transferIds: ids } })
        expect(prompt).toHaveBeenCalledTimes(change === 'host refusal' ? 1 : 0)
        expect(controls.promptParams).toEqual([])
        expect(controls.queuedParams).toEqual([])
        expect(controls.drafts.all()).toMatchObject([{ text }])
        expect(host.textOf(SESSION)).toBe(change === 'earlier edit' ? 'another window' : text)
        expect(host.ended).toEqual([])
        expect(field).toHaveValue(text)
      })
    }
  }

  it('returns the claim and checks the list when the device has lost the draft', async () => {
    const { person, drafts, controls, port } = await replaceWindow('before the read')
    const field = screen.getByRole('textbox', { name: 'Message this session' })
    await person.type(field, 'keep the message')
    await drafts.settled()
    controls.pairedUploads.sent(SESSION)
    const edit = vi.spyOn(port, 'draftSetText')
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await screen.findByRole('dialog', { name: 'Check files' })
    await drafts.settled()
    expect(edit).toHaveBeenCalledTimes(1)
    expect(controls.pairedUploads.texts).toEqual([])
    expect(controls.promptParams).toEqual([])
    expect(controls.queuedParams).toEqual([])
    expect(controls.drafts.all()).toMatchObject([{ text: 'keep the message', attachments: [] }])
    expect(field).toHaveValue('keep the message')
  })

  // These cases are bound at 60 s. Each is jsdom work with at most two real settle waits of 550 ms: about 5 s on a
  // quiet runner for added and reordered files, 2 s for the other two. On a loaded build host the same code ran six
  // times slower for a minute, and the two variants that wait on no timer took 14 s or more. A stuck wait does not
  // hide behind this bound: each waitFor and findBy in the case ends at its own 20 s (test/setup.ts) and names the
  // line that did not come.
  for (const action of ['Send', 'Queue'] as const) {
    for (const change of ['added', 'reordered', 'unchanged', 'unreadable'] as const) {
      it(`${action} preserves the warning after a failed confirmation read with ${change} files`, async () => {
        const reordered = change === 'reordered'
        const { person, port, controls, drafts, ids, finish, opening } =
          await replaceWindow(reordered ? 'before the read' : 'after confirmation')
        await person.click(screen.getByRole('tab', { name: 'Terminal' }))
        const field = screen.getByRole('textbox', { name: 'Message this session' })
        const note = 'keep this note'
        await person.type(field, note)
        await drafts.settled()
        const edit = vi.spyOn(port, 'draftSetText')
        const read = vi.spyOn(port, 'draftCreate')
        read.mockClear()
        read.mockImplementationOnce(async () => {
          expect(edit).toHaveBeenCalledTimes(1)
          if (change === 'added') await finish()
          if (reordered) controls.pairedUploads.kept(SESSION).attachments.reverse()
          throw new Error('Could not confirm this list.')
        })
        if (change === 'unreadable') read.mockRejectedValueOnce(new Error('Second read failed.'))
        const send = () => screen.getByRole('button', { name: 'Send' })
        const press = async () => {
          const button = action === 'Send' ? send() : await reach(person, 'Queue')
          await waitFor(() => expect(button).toBeEnabled())
          await person.click(button)
        }
        const chosen = vi.spyOn(port, action === 'Send' ? 'composerSubmit' : 'composerQueue')
        await press()
        await screen.findByText('Could not confirm this list.')
        expect(read).toHaveBeenCalledTimes(2)
        expect(chosen).not.toHaveBeenCalled()
        expect(controls.promptParams).toEqual([])
        expect(controls.queuedParams).toEqual([])
        expect(field).toHaveValue(note)
        if (change === 'unreadable' || change === 'unchanged') {
          expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
          if (change === 'unreadable') expect(send()).toBeDisabled()
          else expect(send()).toBeEnabled()
          return
        }
        const expected = reordered ? [...ids].reverse() : ids
        const close = await reviewed(reordered ? ['later.pdf', 'shown.pdf'] : ['shown.pdf', 'later.pdf'])
        expect(close).toHaveFocus()
        await drafts.settled()
        expect(controls.drafts.all()).toMatchObject([{ text: note }])
        expect(controls.drafts.all()[0]?.attachments.map((file) => file.transfer_id)).toEqual(expected)
        await afterReview()
        const dismissed = performance.now()
        const clock = vi.spyOn(performance, 'now').mockReturnValue(dismissed)
        try {
          await person.click(close)
          await waitFor(() => expect(close).not.toBeInTheDocument())
          clock.mockReturnValue(dismissed + SETTLE_MS - 1)
          await person.click(send())
          expect(screen.getByTestId('press-dropped')).toHaveTextContent('That press did nothing')
          expect(edit).toHaveBeenCalledTimes(1)
          expect(controls.promptParams).toEqual([])
          expect(controls.queuedParams).toEqual([])
        } finally {
          clock.mockRestore()
        }
        await afterReview()
        await press()
        await waitFor(() => expect(chosen).toHaveBeenCalledTimes(1))
        expect(chosen.mock.calls[0]?.[1]).toBe(opening)
        expect(chosen.mock.calls[0]?.[0]).toMatchObject({ expected: { transferIds: expected } })
        expect(controls.promptParams.length + controls.queuedParams.length).toBe(1)
        expect(edit).toHaveBeenCalledTimes(2)
      }, 60_000)
    }
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const scope of ['no upload', 'share'] as const) {
      it(`blocks a second ${action} and withholds the changed list under ${scope}`, async () => {
        const { person, port, controls, drafts, ids } = await replaceWindow('after the read')
        act(() => {
          if (scope === 'no upload') controls.setRights(['session.view', 'agent.prompt'])
          else controls.standings.say(SESSION, {
            state: 'open', via: 'share', grant_id: '5d0e2a40-77aa-4b2c-9d3e-000000000901',
            actions: ['session.view', 'agent.prompt', 'files.upload'], includes_live_screen: true,
            history_from_ms: null, ends_at_ms: null
          })
        })
        await person.click(screen.getByRole('tab', { name: 'Terminal' }))
        const field = screen.getByRole('textbox', { name: 'Message this session' })
        await person.type(field, 'keep the note')
        const edit = vi.spyOn(port, 'draftSetText')
        const read = vi.spyOn(port, 'draftRead')
        const send = () => screen.getByRole('button', { name: 'Send' })
        await person.click(action === 'Send' ? send() : await reach(person, 'Queue'))
        await waitFor(() => {
          expect(edit).toHaveBeenCalledTimes(1)
          expect(screen.getByText('Files changed')).toBeVisible()
        }, { timeout: 3000 })
        expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
        expect(document.body).not.toHaveTextContent('later.pdf')
        expect(send()).toBeDisabled()
        expect(field).toHaveValue('keep the note')
        await person.click(send())
        expect(await reach(person, 'Queue')).toBeDisabled()
        await person.keyboard('{Escape}')
        await person.click(screen.getByRole('tab', { name: 'Chat' }))
        expect(screen.queryByTestId('m-upload')).toBeNull()
        expect(screen.getByRole('button', { name: 'Attach a photo or file' })).toBeDisabled()
        expect(send()).toBeDisabled()
        await drafts.settled()
        expect(controls.drafts.all()[0]?.attachments.map(file => file.transfer_id)).toEqual(ids)
        expect(edit).toHaveBeenCalledTimes(1)
        expect(controls.submissions).toBe(0)
        expect(read).not.toHaveBeenCalled()
        if (scope === 'no upload') {
          act(() => { controls.setRights(RIGHTS) })
          await reviewed(['shown.pdf', 'later.pdf'])
          expect(controls.submissions).toBe(0)
        }
      }, 15000)
    }
  }

  for (const via of ['Escape', 'Back to draft'] as const) {
    it(`drops an immediate Send after closing the changed file list with ${via}`, async () => {
      const { person, controls, port, draftId, ids } = await replaceWindow('after the read')
      await person.click(screen.getByRole('tab', { name: 'Terminal' }))
      await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'read before sending')
      const send = () => screen.getByRole('button', { name: /^Send/ })
      const submit = vi.spyOn(port, 'composerSubmit')
      const edit = vi.spyOn(port, 'draftSetText')
      await person.click(send())
      const close = await reviewed(['shown.pdf', 'later.pdf'])
      expect(close).toHaveFocus()
      expect(edit).toHaveBeenCalledTimes(1)
      await afterReview()
      // Keep the press inside the settle time even if focus restoration or a role query takes longer.
      const dismissed = performance.now()
      const clock = vi.spyOn(performance, 'now').mockReturnValue(dismissed)
      try {
        if (via === 'Escape') await person.keyboard('{Escape}')
        else await person.click(close)
        await waitFor(() => expect(close).not.toBeInTheDocument())
        await composerLineHasFocus()
        clock.mockReturnValue(dismissed + SETTLE_MS - 1)
        await person.click(send())
        expect(screen.getByTestId('press-dropped')).toHaveTextContent('That press did nothing')
        expect(edit).toHaveBeenCalledTimes(1)
        expect(submit).not.toHaveBeenCalled()
        expect(controls.promptParams).toEqual([])
        expect(controls.queuedParams).toEqual([])
        expect(controls.drafts.all()).toMatchObject([{ text: 'read before sending' }])
        expect(controls.drafts.all()[0]?.attachments.map((file) => file.transfer_id)).toEqual(ids)
      } finally {
        clock.mockRestore()
      }
      await afterReview()
      await person.click(send())
      await waitFor(() => expect(submit).toHaveBeenCalledTimes(1))
      expect(submit.mock.calls[0]?.[0]).toMatchObject({ draft_id: draftId, text: null })
      expect(edit).toHaveBeenCalledTimes(2)
      expect(controls.promptParams).toHaveLength(1)
      expect(controls.queuedParams).toEqual([])
    })
  }

  for (const event of ['account', 'access', 'opening'] as const) {
    it(`withdraws the changed file list when the ${event} changes`, async () => {
      const { port, controls } = fakeHost()
      controls.account.set(signedIn('aa'))
      controls.reachAsPhone({ rights: RIGHTS, organisation: true })
      const host = controls.pairedUploads
      const seed = async (name: string, key: string) => {
        const file = host.send({ name, bytes: new Uint8Array([1, 2]) }, SESSION, key)
        host.finish(key)
        return file
      }
      const a = await seed('shown.pdf', 'f7000000-0000-4000-8000-000000000001')
      const b = await seed('later.pdf', 'f7000000-0000-4000-8000-000000000002')
      host.bind({ session_id: SESSION, text: '', transfer_id: a.transfer_id })
      const { person } = await mountPhone(port, 'ios')
      await screen.findByText('Added to this draft')
      await screen.findByText(/Not added to a draft yet/)
      await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'same visible count')
      host.bind({ session_id: SESSION, text: '', transfer_id: b.transfer_id })
      await person.click(screen.getByRole('button', { name: /^Send/ }))
      const close = await reviewed(['shown.pdf', 'later.pdf'])
      act(() => {
        if (event === 'account') controls.account.set(signedIn('bb'))
        if (event === 'access') controls.setRights(['session.view'])
        if (event === 'opening') controls.standings.say(SESSION, { state: 'ended', reason: 'revoked' })
      })
      await waitFor(() => expect(close).not.toBeInTheDocument())
      expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
      expect(controls.promptParams).toEqual([])
      expect(controls.queuedParams).toEqual([])
      expect(host.ended).toEqual([])
    })
  }

  it('waits for the confirmed list and checks it again on a fresh press in Terminal', async () => {
    const { person, port, controls, drafts, finish } = await replaceWindow('after confirmation')
    await person.click(screen.getByRole('tab', { name: 'Terminal' }))
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'keep this draft')
    const send = () => screen.getByRole('button', { name: /^Send/ })
    await drafts.settled()
    expect(screen.queryByTestId('draft-attachments')).toBeNull()
    expect(screen.getByTestId('composer-form')).toHaveAttribute('data-files', '2')
    const seen = vi.spyOn(port, 'draftCreate')
    const previous = seen.mock.calls.length
    const answer = () => ({ value: controls.pairedUploads.kept(SESSION), receipt: null, action_id: null, answer_lost: false })
    let resume: () => void = () => undefined
    const paused = new Promise<void>((resolve) => { resume = resolve })
    seen.mockImplementationOnce(async () => {
      await finish()
      return answer()
    }).mockImplementationOnce(async () => {
      await paused
      return answer()
    })
    await person.click(send())
    await waitFor(() => expect(seen).toHaveBeenCalledTimes(previous + 2))
    expect(send()).toBeDisabled()
    expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
    await act(async () => {
      resume()
      await paused
    })
    const dismiss = await reviewed(['shown.pdf', 'later.pdf'])
    expect(dismiss).toHaveFocus()
    expect(controls.promptParams).toEqual([])
    await person.keyboard('{Escape}')
    await waitFor(() => expect(dismiss).not.toBeInTheDocument())
    await composerLineHasFocus()
    expect(controls.promptParams).toEqual([])
    await afterReview()
    controls.pairedUploads.kept(SESSION).attachments.reverse()
    await person.click(send())
    const back = await reviewed(['later.pdf', 'shown.pdf'])
    await afterReview()
    await person.click(back)
    expect(controls.promptParams).toEqual([])
    expect(controls.queuedParams).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
    expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue('keep this draft')
  })

  it('withdraws the changed file list while the files refresh again', async () => {
    const { person, uploads, controls, drafts, port, ids } = await replaceWindow('after the read')
    const field = screen.getByRole('textbox', { name: 'Message this session' })
    await person.type(field, 'hold this draft')
    const send = () => screen.getByRole('button', { name: /^Send/ })
    await person.click(send())
    const close = await reviewed(['shown.pdf', 'later.pdf'])
    controls.pairedUploads.kept(SESSION).attachments.reverse()
    let resume: () => void = () => undefined
    const paused = new Promise<void>((resolve) => { resume = resolve })
    vi.spyOn(port, 'draftCreate').mockImplementationOnce(async () => {
      await paused
      return { value: controls.pairedUploads.kept(SESSION), receipt: null, action_id: null, answer_lost: false }
    })
    let refreshed: Promise<void> | undefined
    act(() => {
      refreshed = uploads.reconcile(SESSION)
    })
    await waitFor(() => expect(close).not.toBeInTheDocument())
    expect(send()).toBeDisabled()
    expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
    await act(async () => {
      resume()
      await refreshed
    })
    await drafts.settled()
    expect(screen.queryByRole('dialog', { name: 'Check files' })).toBeNull()
    expect(drafts.draft(SESSION).attachments.map((file) => file.transferId)).toEqual([...ids].reverse())
    expect(controls.promptParams).toEqual([])
    expect(controls.queuedParams).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
    expect(field).toHaveValue('hold this draft')
    expect(send()).toBeEnabled()
  })

  it('shows a changed file order and waits for another press', async () => {
    const { person, drafts, controls, ids } = await replaceWindow('before the read')
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'check the order')
    // The other window has rebound the first transfer after the second one.
    controls.pairedUploads.kept(SESSION).attachments.reverse()
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    const back = await reviewed(['later.pdf', 'shown.pdf'])
    await afterReview()
    await person.click(back)
    await afterReview()
    await drafts.settled()
    expect(drafts.draft(SESSION).attachments.map((file) => file.transferId)).toEqual([...ids].reverse())
    expect(controls.promptParams).toHaveLength(0)
    expect(controls.drafts.all()).toMatchObject([{ text: 'check the order' }])
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(controls.promptParams).toHaveLength(1)
    })
  })

  it('keeps a refused read out of the next opening and lets that screen retry', async () => {
    const { person, drafts, controls, port, opening } = await replaceWindow('before the read')
    const read = vi.spyOn(port, 'draftCreate').mockRejectedValue(new Error('cannot confirm files'))
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'check after opening')
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await screen.findByText('cannot confirm files')
    expect(screen.getByRole('button', { name: /^Send/ })).toBeDisabled()
    const remove = screen.getByRole('button', { name: /^Remove shown.pdf/ })
    expect(remove).toBeDisabled()
    await person.click(remove)
    await drafts.settled()
    expect(controls.drafts.all()).toMatchObject([{ text: 'check after opening' }])
    read.mockRestore()
    await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    await openRow(person)
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /^Send/ })).toBeEnabled()
    })
    expect(controls.standings.tokenOf(SESSION)).not.toBe(opening)
    expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue('check after opening')
    expect(controls.promptParams).toHaveLength(0)
    expect(controls.pairedUploads.ended).toHaveLength(0)
    expect(drafts.snapshot().problem).toBeNull()
    expect(controls.drafts.all()).toMatchObject([{ text: 'check after opening' }])
    // Reopening restored the text. No keystroke shortened the new Send control's settle period.
    await act(async () => {
      await new Promise<void>((done) => setTimeout(done, SETTLE_MS + 50))
    })
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(controls.promptParams).toHaveLength(1)
    })
  })

  it('does not submit from a replaced opening after its file read answers', async () => {
    const { person, drafts, controls, port, opening } = await replaceWindow('before the read')
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'keep across sessions')
    const read = vi.spyOn(port, 'draftCreate')
    const previous = read.mock.calls.length
    let release: () => void = () => undefined
    const waiting = new Promise<void>((resolve) => {
      release = resolve
    })
    read.mockImplementationOnce(async () => {
      await waiting
      return { value: controls.pairedUploads.kept(SESSION), receipt: null, action_id: null, answer_lost: false }
    })
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(read.mock.calls.length).toBeGreaterThan(previous)
    })
    await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    await openRow(person)
    expect(controls.standings.tokenOf(SESSION)).not.toBe(opening)
    await act(async () => {
      release()
      await waiting
    })
    await waitFor(() => {
      expect(screen.getByRole('button', { name: /^Send/ })).toBeEnabled()
    })
    await drafts.settled()
    expect(controls.promptParams).toEqual([])
    expect(controls.queuedParams).toEqual([])
    expect(controls.pairedUploads.ended).toEqual([])
    expect(controls.drafts.all()).toMatchObject([{ text: 'keep across sessions' }])
  })

  for (const action of ['Send', 'Queue'] as const) {
    for (const timing of ['before the read', 'after the read', 'during the write'] as const) {
      it(`${action} requires the files shown at the press when the second bind finishes ${timing}`, async () => {
        const { person, drafts, uploads, controls, port, opening, ids, draftId } = await replaceWindow(timing)
        const refresh = vi.spyOn(uploads, 'reconcile')
        const edit = vi.spyOn(port, 'draftSetText')
        const bind = vi.spyOn(port, 'draftAddAttachment')
        const submit = vi.spyOn(port, 'composerSubmit')
        const queue = vi.spyOn(port, 'composerQueue')
        const chosen = action === 'Send' ? submit : queue
        const other = action === 'Send' ? queue : submit
        // A sheet that was closed stands, inert, while it leaves, with its Queue item in it. The press waits
        // until that sheet has gone, so that it reaches the item of the sheet that opens now.
        const sheetLeft = async () => {
          await waitFor(() => {
            expect(screen.queryByRole('button', { name: 'Queue' })?.closest('[inert]') ?? null).toBeNull()
          })
        }
        const press = async () => {
          if (action === 'Queue') await sheetLeft()
          const button = action === 'Send' ? screen.getByRole('button', { name: /^Send/ }) : await reach(person, 'Queue')
          await waitFor(() => {
            expect(button).toBeEnabled()
          })
          await person.click(button)
        }
        const field = screen.getByRole('textbox', { name: 'Message this session' })
        await person.type(field, 'check the draft')
        await drafts.settled()
        const claim = vi.spyOn(port, 'deviceDraftSave')
        if (timing !== 'before the read') {
          expect(lineOfFile('later.pdf').getByTestId('upload-line')).toHaveTextContent('Not added to a draft yet')
          expect(drafts.draft(SESSION).attachments.map((file) => file.name)).toEqual(['shown.pdf'])
          if (timing === 'during the write') {
            const control = action === 'Send' ? screen.getByRole('button', { name: /^Send/ }) : await reach(person, 'Queue')
            expect(control).toBeDisabled()
            if (action === 'Queue') await person.keyboard('{Escape}')
            await act(async () => { await uploads.reconcile(SESSION) })
          } else await press()
          await waitFor(() => {
            const sent = submit.mock.calls.length + queue.mock.calls.length > 0
            expect(sent || screen.queryAllByText('Added to this draft').length === 2).toBe(true)
          })
          expect(chosen).not.toHaveBeenCalled()
          expect(other).not.toHaveBeenCalled()
          expect(edit).toHaveBeenCalledTimes(timing === 'during the write' ? 0 : 1)
          expect(controls.pairedUploads.texts).toEqual([])
          expect(refresh).toHaveBeenCalledTimes(1)
          expect(refresh).toHaveBeenCalledWith(SESSION)
          if (timing === 'after the read') {
            const back = await reviewed(['shown.pdf', 'later.pdf'])
            await afterReview()
            await person.click(back)
            if (action === 'Send') await afterReview()
          }
          expect(chosen).not.toHaveBeenCalled()
          expect(field).toHaveValue('check the draft')
          expect(controls.pairedUploads.ended).toEqual([])
        }
        // Both files were visible before the press, or the person can see them now and press again.
        expect(screen.getAllByText('Added to this draft')).toHaveLength(2)
        expect(drafts.draft(SESSION).attachments.map((file) => file.handle?.transfer_id)).toEqual(ids)
        expect(lineOfFile('shown.pdf').getByTestId('upload-line')).toHaveTextContent('Added to this draft')
        expect(lineOfFile('later.pdf').getByTestId('upload-line')).toHaveTextContent('Added to this draft')
        expect(bind).not.toHaveBeenCalled()
        await drafts.settled()
        expect(chosen).not.toHaveBeenCalled()
        expect(controls.drafts.all()).toMatchObject([{ text: 'check the draft' }])
        expect(controls.drafts.all()[0]?.attachments.map((file) => file.transfer_id)).toEqual(ids)
        expect(drafts.snapshot().kept).toEqual([])
        claim.mockClear()
        await press()
        await waitFor(() => {
          expect(chosen).toHaveBeenCalledTimes(1)
        })
        expect(other).not.toHaveBeenCalled()
        expect(edit.mock.calls.at(-1)?.[2]).toEqual({
          text: 'check the draft', expected: { draftId, revision: '3', transferIds: ids }
        })
        expect(chosen.mock.calls[0]?.[0]).toMatchObject({
          draft_id: draftId, text: null, expected: { draftId, revision: '4', transferIds: ids }
        })
        expect(chosen.mock.calls[0]?.[1]).toBe(opening)
        expect(claim.mock.calls[0]?.[0].attachments.map((file) => file.transfer_id)).toEqual(ids)
        await expect(claim.mock.results[0]?.value).resolves.toMatchObject({ outcome: 'stored' })
        await waitFor(() => {
          expect(screen.queryByTestId('m-upload')).toBeNull()
        })
        await drafts.settled()
        expect(controls.drafts.all()).toEqual([])
      })
    }
  }
})
