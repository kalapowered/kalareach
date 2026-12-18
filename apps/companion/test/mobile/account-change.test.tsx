/**
 * The phone's composer at a change of the account (KR-REQ-13.12): a file that was still being read
 * when the account changed is not sent for the new one, and a card the device kept for an earlier
 * sign-in is not offered to the account in force. The host is the scripted one.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, render, renderHook, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { useEffect, type ReactNode } from 'react'

import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { AttachmentHandle, OpenUpload } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'
import { openRow } from './open-row'
import { usePairedFiles, type PromptOfDraft } from '../../src/mobile/usePairedFiles'
import type { AccountView } from '../../src/model/account'
import { startDraft, type DraftAttachment } from '../../src/model/drafts'
import { UNREADABLE_WORDS } from '../../src/model/paired-uploads'
import { attachContribution } from '../../src/model/manual-paths'
import { anyFileInput, attachControl } from './attach'
import { FILES_OF_EARLIER_SIGN_IN_REMOVED, KEPT_FOR_ITS_ACCOUNT, SIGN_IN_AGAIN } from '../../src/model/transfer-words'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const RIGHTS = ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] as const

afterEach(cleanup)

const tick = () => new Promise<void>((resolve) => setTimeout(resolve, 0))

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

function handleOf(id: string): AttachmentHandle {
  return {
    transfer_id: id,
    environment_id: 'env',
    byte_len: '10',
    content_digest: 'b'.repeat(64),
    declared_media_type: 'application/pdf',
    original_file_name: `${id}.pdf`,
    presented_as_image: false,
    session_id: null,
    preview: null,
    published_at_ms: '1',
    expires_at_ms: '2',
    submitted: false
  }
}

describe('open uploads in the phone fixture', () => {
  it('lists a late publication only for the account that started it', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    controls.account.set(signedIn('aa'))
    const subject = { sessionId: SESSION, sessionEpoch: '1' }
    const first = port.attachmentUploadBytes({ name: 'first.pdf', bytes: new Uint8Array(3) }, subject, 'first', 'aa')
    expect((await port.uploadsOpen('aa')).map((row) => row.key)).toEqual(['first'])
    controls.account.set(signedIn('bb'))
    await expect(port.uploadsOpen('aa')).rejects.toMatchObject({ message: SIGN_IN_AGAIN })
    await expect(port.uploadsOpen()).rejects.toMatchObject({ message: SIGN_IN_AGAIN })
    await expect(port.uploadsOpen('bb')).resolves.toEqual([])
    controls.pairedUploads.finish('first')
    const earlier = await first
    const second = port.attachmentUploadBytes({ name: 'second.pdf', bytes: new Uint8Array(5) }, subject, 'second', 'bb')
    controls.pairedUploads.finish('second')
    const current = await second
    const handles = async (mark: string) => (await port.uploadsOpen(mark)).map((row) => row.handle)
    expect(await handles('bb')).toEqual([current])
    await expect(port.uploadCancel('first', 'bb')).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
    controls.account.set(signedIn('aa'))
    expect(await handles('aa')).toEqual([earlier])
    controls.pairedUploads.keep(SESSION, earlier)
    await expect(port.uploadsOpen('aa')).resolves.toEqual([])
    controls.account.set(signedIn('bb'))
    expect(await handles('bb')).toEqual([current])
  })

  it('keeps the same list across sign-ins on a host without an organisation', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: false })
    controls.account.set(signedIn('aa'))
    const subject = { sessionId: SESSION, sessionEpoch: '1' }
    const pending = port.attachmentUploadBytes({ name: 'kept.pdf', bytes: new Uint8Array(4) }, subject, 'kept', 'aa')
    controls.pairedUploads.finish('kept')
    const handle = await pending
    controls.account.set(signedIn('bb'))
    expect((await port.uploadsOpen('bb')).map((row) => row.handle)).toEqual([handle])
  })
})

describe('a file being read when the account changes', () => {
  it('is not sent for the new account, and its card is off the screen with the words for it', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    const status = vi.spyOn(port, 'accountStatus')
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await attachControl()
    // The window has read the account once: what follows is a change.
    await waitFor(() => {
      expect(status).toHaveBeenCalled()
    })
    await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))

    let release: () => void = () => undefined
    const read = new Promise<void>((resolve) => {
      release = resolve
    })
    const reading = vi.spyOn(File.prototype, 'arrayBuffer').mockImplementation(() => read.then(() => new ArrayBuffer(12)))
    try {
      const input = anyFileInput()
      await person.upload(input, new File([new Uint8Array(12)], 'report.pdf', { type: 'application/pdf' }))
      expect(screen.getByText('report.pdf')).toBeInTheDocument()

      controls.account.set(signedIn('aa'))
      expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
      await waitFor(() => {
        expect(screen.queryByTestId('m-upload')).toBeNull()
      })

      release()
      // Long enough for the read to end and the upload, were it to start, to reach the host.
      await new Promise((resolve) => setTimeout(resolve, 100))
      expect(controls.pairedUploads.started).toHaveLength(0)
      expect(screen.queryByText(/was not sent/)).toBeNull()
    } finally {
      reading.mockRestore()
    }
  })
})

describe('files picked on the phone, when the account changes before their turn', () => {
  const app: { uploads: ReturnType<typeof useApp>['uploads'] | null; drafts: ReturnType<typeof useApp>['drafts'] | null } = {
    uploads: null,
    drafts: null
  }
  /** Gives the case the stores the screens share. */
  function Probe(): null {
    const { uploads, drafts } = useApp()
    useEffect(() => {
      app.uploads = uploads
      app.drafts = drafts
    }, [uploads, drafts])
    return null
  }

  /** A session screen of a phone whose account has been read once, so that what follows is a change. */
  async function opened() {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    const status = vi.spyOn(port, 'accountStatus')
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <Probe />
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await attachControl()
    await waitFor(() => {
      expect(status).toHaveBeenCalled()
    })
    await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))
    const input = anyFileInput()
    const uploads = app.uploads
    const drafts = app.drafts
    if (uploads === null || drafts === null) throw new Error('the stores were not read')
    return { port, controls, person, input, uploads, drafts }
  }

  it('shows nothing of a file whose read failed after the account changed: no row, no name, no announcement', async () => {
    const { controls, person, input, uploads } = await opened()
    let fail: () => void = () => undefined
    const read = new Promise<ArrayBuffer>((_, reject) => {
      fail = () => {
        reject(new Error('EFAULT'))
      }
    })
    const reading = vi.spyOn(File.prototype, 'arrayBuffer').mockImplementation(() => read)
    try {
      await person.upload(input, new File([new Uint8Array(12)], 'photo.jpg', { type: 'image/jpeg' }))
      expect(screen.getByText('photo.jpg')).toBeInTheDocument()
      controls.account.set(signedIn('aa'))
      expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
      await waitFor(() => {
        expect(screen.queryByTestId('m-upload')).toBeNull()
      })

      fail()
      // Long enough for the failure to reach the hand-over and, were it to show anything, to show it.
      await new Promise((resolve) => setTimeout(resolve, 100))
      expect(uploads.snapshot().size).toBe(0)
      expect(screen.queryByText(/photo\.jpg/)).toBeNull()
      expect(controls.pairedUploads.started).toHaveLength(0)
    } finally {
      reading.mockRestore()
    }
  })

  it('reads no file that waited for another when the account changed: it is the earlier sign-in’s', async () => {
    const { controls, person, input } = await opened()
    const reading = vi.spyOn(File.prototype, 'arrayBuffer')
    try {
      await person.upload(input, [
        new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }),
        new File([new Uint8Array(4)], 'two.pdf', { type: 'application/pdf' })
      ])
      await waitFor(() => {
        expect(controls.pairedUploads.started).toHaveLength(1)
      })
      const first = controls.pairedUploads.started[0]?.key ?? ''
      controls.account.set(signedIn('aa'))
      expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
      act(() => {
        controls.pairedUploads.finish(first)
      })
      // Long enough for the second file's turn to come and, were it to be read, for the read to begin.
      await new Promise((resolve) => setTimeout(resolve, 100))
      expect(reading.mock.contexts.map((file) => (file as File).name)).toEqual(['one.pdf'])
      expect(controls.pairedUploads.started).toHaveLength(1)
    } finally {
      reading.mockRestore()
    }
  })

  it('reads and starts a file of the new sign-in while the earlier one’s upload is still held at the host, and shows nothing of the earlier file', async () => {
    const { port, controls, person, input, uploads } = await opened()
    const reading = vi.spyOn(File.prototype, 'arrayBuffer')
    try {
      await person.upload(input, new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }))
      await waitFor(() => {
        expect(controls.pairedUploads.started).toHaveLength(1)
      })
      controls.account.set(signedIn('aa'))
      await expect(port.uploadsOpen('aa')).resolves.toEqual([])
      expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
      await waitFor(() => {
        expect(screen.queryByTestId('m-upload')).toBeNull()
      })

      // The application keeps the first upload for its own account and gives no answer while this one
      // is signed in: the new sign-in's file is read and started all the same.
      // The first pick closed the sheet and took its file field out of the page: the next pick opens it again.
      await person.upload(anyFileInput(), new File([new Uint8Array(4)], 'two.pdf', { type: 'application/pdf' }))
      await waitFor(() => {
        expect(controls.pairedUploads.started).toHaveLength(2)
      })
      expect(reading.mock.contexts.map((file) => (file as File).name)).toEqual(['one.pdf', 'two.pdf'])
      expect([...uploads.snapshot().values()].map((row) => row.name)).toEqual(['two.pdf'])
      expect(screen.queryByText(/one\.pdf/)).toBeNull()
      expect(screen.getByText('two.pdf')).toBeInTheDocument()
    } finally {
      reading.mockRestore()
    }
  })

  it('shows nothing when the application answers the earlier file’s call that the file is kept, after the account changed and the next file began', async () => {
    const { port, controls, person, input, uploads } = await opened()
    await person.upload(input, new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }))
    await waitFor(() => {
      expect(controls.pairedUploads.started).toHaveLength(1)
    })
    const first = controls.pairedUploads.started[0]?.key ?? ''
    controls.account.set(signedIn('aa'))
    await expect(port.uploadsOpen('aa')).resolves.toEqual([])
    expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
    await person.upload(anyFileInput(), new File([new Uint8Array(4)], 'two.pdf', { type: 'application/pdf' }))
    await waitFor(() => {
      expect(controls.pairedUploads.started).toHaveLength(2)
    })
    controls.pairedUploads.refuseRetaining(first, { code: 'PERMISSION_DENIED', message: KEPT_FOR_ITS_ACCOUNT })
    // Long enough for the answer to reach the page and, were it to show anything, to show it.
    await new Promise((resolve) => setTimeout(resolve, 100))
    expect(screen.queryByText(/one\.pdf/)).toBeNull()
    expect(screen.queryByText(/was not sent/)).toBeNull()
    expect(screen.getByText('two.pdf')).toBeInTheDocument()
    expect([...uploads.snapshot().values()].map((row) => row.name)).toEqual(['two.pdf'])
  })

  it('keeps the card of a file the application keeps for its account when the account is followed A, B, A with its replies late, and adds the file once it is published', async () => {
    const { port, controls, person, input, drafts } = await opened()
    // The account in force is A, and the window has read it.
    const status = vi.spyOn(port, 'accountStatus')
    controls.account.set(signedIn('aa'))
    await waitFor(() => {
      expect(status.mock.calls.length).toBeGreaterThan(1)
    })
    await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))
    await tick()
    await person.upload(input, new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }))
    await waitFor(() => {
      expect(controls.pairedUploads.started).toHaveLength(1)
    })
    const first = controls.pairedUploads.started[0]?.key ?? ''
    // The account goes to B and back to A, and the application's replies to the page's reads of it are
    // late: the page has been told of both, and has read neither.
    const replies: Array<(view: AccountView) => void> = []
    status.mockImplementation(
      () =>
        new Promise<AccountView>((resolve) => {
          replies.push(resolve)
        })
    )
    controls.account.set(signedIn('bb'))
    controls.account.set(signedIn('aa'))
    await waitFor(() => {
      expect(replies).toHaveLength(2)
    })
    // The application keeps the file for its account while the replies are out.
    controls.pairedUploads.refuseRetaining(first, { code: 'PERMISSION_DENIED', message: KEPT_FOR_ITS_ACCOUNT })
    // Then the replies come, the older one last: the account is A, as it was.
    replies[1]?.(signedIn('aa'))
    replies[0]?.(signedIn('bb'))
    // Long enough for the answer and the replies to reach the page and, were they to change anything, to change it.
    await new Promise((resolve) => setTimeout(resolve, 100))
    expect(screen.queryByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeNull()
    expect(screen.queryByText(/was not sent/)).toBeNull()
    expect(screen.getByText('one.pdf')).toBeInTheDocument()
    expect(drafts.draft(SESSION).attachments.map((each) => [each.localId, each.upload])).toEqual([[first, 'uploading']])

    // The account's own connection takes the upload up, and the host publishes the file.
    controls.pairedUploads.resume(first)
    controls.pairedUploads.publishing(first)
    controls.pairedUploads.finish(first)
    controls.pairedUploads.leave([
      {
        key: first,
        state: 'published',
        sessionId: SESSION,
        fileName: 'one.pdf',
        byteLen: 3,
        acknowledgedChunks: 1,
        chunks: 1,
        stage: null,
        handle: handleOf('11111111-1111-4111-8111-000000000001'),
        said: null
      }
    ])
    const add = await screen.findByRole('button', { name: 'Add to draft' })
    expect(screen.queryByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeNull()
    await person.click(add)
    await waitFor(() => {
      expect(controls.pairedUploads.binds).toHaveLength(1)
    })
    // The card that stood for the file while it was sent is the added file now: one card, uploaded.
    await waitFor(() => {
      expect(drafts.draft(SESSION).attachments.map((each) => [each.localId, each.upload, each.handle?.transfer_id])).toEqual([
        [first, 'uploaded', '11111111-1111-4111-8111-000000000001']
      ])
    })
  })

  it('follows a file the application keeps for its account when the answer came while the list of the account in force hid the file, and adds it once it is published', async () => {
    const { port, controls, person, input, uploads, drafts } = await opened()
    const open = port.uploadsOpen.bind(port)
    const listed = vi.spyOn(port, 'uploadsOpen')
    const status = vi.spyOn(port, 'accountStatus')
    try {
      controls.account.set(signedIn('aa'))
      await waitFor(() => {
        expect(status.mock.calls.length).toBeGreaterThan(1)
      })
      await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))
      await tick()
      await person.upload(input, new File([new Uint8Array(3)], 'one.pdf', { type: 'application/pdf' }))
      await waitFor(() => {
        expect(controls.pairedUploads.started).toHaveLength(1)
      })
      const first = controls.pairedUploads.started[0]?.key ?? ''
      // The account goes to B and back to A and the replies to the page's reads of it are late. While
      // B is signed in the application lists the uploads of B only, and A's file is not among them.
      const replies: Array<(view: AccountView) => void> = []
      status.mockImplementation(
        () =>
          new Promise<AccountView>((resolve) => {
            replies.push(resolve)
          })
      )
      listed.mockImplementation(async (mark) => (await open(mark)).filter((each) => each.key !== first))
      controls.account.set(signedIn('bb'))
      controls.account.set(signedIn('aa'))
      await waitFor(() => {
        expect(replies).toHaveLength(2)
      })
      controls.pairedUploads.refuseRetaining(first, { code: 'PERMISSION_DENIED', message: KEPT_FOR_ITS_ACCOUNT })
      replies[1]?.(signedIn('aa'))
      replies[0]?.(signedIn('bb'))
      // Long enough for the answer and the replies to reach the page, and for the page to read the list again.
      await new Promise((resolve) => setTimeout(resolve, 100))
      expect(screen.queryByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeNull()
      expect([...uploads.snapshot().values()].map((row) => [row.key, row.phase.kind])).toEqual([[first, 'refused']])
      expect(drafts.draft(SESSION).attachments.map((each) => [each.localId, each.upload])).toEqual([[first, 'uploading']])

      // A is signed in, the application lists its file again, and the host publishes it.
      listed.mockImplementation((mark) => open(mark))
      controls.pairedUploads.resume(first)
      controls.pairedUploads.publishing(first)
      controls.pairedUploads.finish(first)
      controls.pairedUploads.leave([
        {
          key: first,
          state: 'published',
          sessionId: SESSION,
          fileName: 'one.pdf',
          byteLen: 3,
          acknowledgedChunks: 1,
          chunks: 1,
          stage: null,
          handle: handleOf('11111111-1111-4111-8111-000000000001'),
          said: null
        }
      ])
      // The refused row follows the application's list: it is the published file now, with its handle.
      await waitFor(() => {
        expect([...uploads.snapshot().values()].map((row) => [row.key, row.phase.kind, row.handle?.transfer_id])).toEqual([
          [first, 'kept', '11111111-1111-4111-8111-000000000001']
        ])
      })
      const add = await screen.findByRole('button', { name: 'Add to draft' })
      await person.click(add)
      await waitFor(() => {
        expect(controls.pairedUploads.binds).toHaveLength(1)
      })
      await waitFor(() => {
        expect(drafts.draft(SESSION).attachments.map((each) => [each.localId, each.upload, each.handle?.transfer_id])).toEqual([
          [first, 'uploaded', '11111111-1111-4111-8111-000000000001']
        ])
      })
    } finally {
      listed.mockRestore()
      status.mockRestore()
    }
  })

  it('takes the card of a file whose read failed before the account changed off the composer, with its name and size', async () => {
    const { controls, person, input } = await opened()
    const reading = vi.spyOn(File.prototype, 'arrayBuffer').mockImplementation(() => Promise.reject(new Error('EFAULT')))
    try {
      await person.upload(input, new File([new Uint8Array(12)], 'photo.jpg', { type: 'image/jpeg' }))
      expect(await screen.findByText(UNREADABLE_WORDS)).toBeInTheDocument()
      expect(screen.getByText('photo.jpg')).toBeInTheDocument()

      controls.account.set(signedIn('aa'))
      await waitFor(() => {
        expect(screen.queryByTestId('m-upload')).toBeNull()
      })
      expect(screen.queryByText(/photo\.jpg/)).toBeNull()
      expect(screen.getByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
    } finally {
      reading.mockRestore()
    }
  })

  it('takes the card of a file the person cancelled before the account changed off the composer, with its name and size', async () => {
    const { controls, person, input } = await opened()
    const reading = vi.spyOn(File.prototype, 'arrayBuffer').mockImplementation(() => new Promise<ArrayBuffer>(() => undefined))
    try {
      await person.upload(input, new File([new Uint8Array(12)], 'photo.jpg', { type: 'image/jpeg' }))
      await person.click(await screen.findByRole('button', { name: 'Cancel sending photo.jpg' }))
      expect(await screen.findByText('Cancelled.')).toBeInTheDocument()
      expect(screen.getByText('photo.jpg')).toBeInTheDocument()

      controls.account.set(signedIn('aa'))
      await waitFor(() => {
        expect(screen.queryByTestId('m-upload')).toBeNull()
      })
      expect(screen.queryByText(/photo\.jpg/)).toBeNull()
      expect(screen.getByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
    } finally {
      reading.mockRestore()
    }
  })
})

describe('a card the device kept for an earlier sign-in', () => {
  const card = (id: string): DraftAttachment => ({
    localId: `file-${id}`,
    transferId: id,
    name: `${id}.pdf`,
    byteLen: 10,
    mediaType: 'application/pdf',
    presentedAsImage: false,
    upload: 'uploaded',
    acceptedUpstream: false,
    handle: handleOf(id)
  })

  it('is dropped from the composer unless the application lists it or the kept draft holds it', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    controls.pairedUploads.leave([
      {
        key: 'listed-1',
        state: 'published',
        sessionId: SESSION,
        fileName: 'listed.pdf',
        byteLen: 10,
        acknowledgedChunks: 0,
        chunks: 0,
        stage: null,
        handle: handleOf('t-listed'),
        said: null
      }
    ])
    controls.pairedUploads.keep(SESSION, handleOf('t-bound'))
    const attachments = [card('t-listed'), card('t-bound'), card('t-foreign')]
    const draft = { ...startDraft('composer', { sessionId: SESSION, applicationInstanceId: null, agentBindingRevision: null }, 1), attachments }
    const changes: ((files: readonly DraftAttachment[]) => readonly DraftAttachment[])[] = []
    const wrapper = ({ children }: { children: ReactNode }) => <AppProvider port={port}>{children}</AppProvider>
    renderHook(
      () =>
        usePairedFiles({
          alreadyApplied: () => false,
          active: true,
          busy: false,
          prompts: [],
          holdAction: () => undefined,
          surface: 'ios',
          sessionId: SESSION,
          draft,
          nameSession: () => Promise.resolve({ sessionId: SESSION, sessionEpoch: '1' }),
          changeFiles: (change) => changes.push(change),
          removed: { current: new Set<string>() }
        }),
      { wrapper }
    )
    await waitFor(() => {
      expect(changes).toHaveLength(1)
    })
    const left = changes[0]?.(attachments) ?? []
    expect(left.map((each) => each.transferId)).toEqual(['t-listed', 't-bound'])
  })

  it('has the kept draft’s other files shown as bound cards by transfer, and no second card for one it has', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    // The kept draft holds a file the composer has (as a card named by an upload key) and one it has not.
    controls.pairedUploads.keep(SESSION, handleOf('t-card'))
    controls.pairedUploads.keep(SESSION, handleOf('t-only-kept'))
    const own: DraftAttachment = { ...card('t-card'), localId: 'an-upload-key' }
    const draft = {
      ...startDraft('composer', { sessionId: SESSION, applicationInstanceId: null, agentBindingRevision: null }, 1),
      attachments: [own]
    }
    const changes: ((files: readonly DraftAttachment[]) => readonly DraftAttachment[])[] = []
    const wrapper = ({ children }: { children: ReactNode }) => <AppProvider port={port}>{children}</AppProvider>
    renderHook(
      () =>
        usePairedFiles({
          alreadyApplied: () => false,
          active: true,
          busy: false,
          prompts: [],
          holdAction: () => undefined,
          surface: 'ios',
          sessionId: SESSION,
          draft,
          nameSession: () => Promise.resolve({ sessionId: SESSION, sessionEpoch: '1' }),
          changeFiles: (change) => changes.push(change),
          removed: { current: new Set<string>() }
        }),
      { wrapper }
    )
    await waitFor(() => {
      expect(changes).toHaveLength(1)
    })
    const after = changes[0]?.([own]) ?? []
    expect(after.map((each) => [each.localId, each.transferId])).toEqual([
      ['an-upload-key', 't-card'],
      ['file-t-only-kept', 't-only-kept']
    ])
  })
})

describe('the files the device kept for the account in force, after a change of account', () => {
  it('are shown again as bound cards, once each', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    controls.pairedUploads.keep(SESSION, handleOf('t-kept'))
    const status = vi.spyOn(port, 'accountStatus')
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    // The kept draft's file has a card when the session opens, with nothing sent from this window.
    await waitFor(() => {
      expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
    })
    expect(screen.getByTestId('m-upload')).toHaveTextContent('t-kept.pdf')
    expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
    await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))

    controls.account.set(signedIn('aa'))
    controls.pairedUploads.keep(SESSION, handleOf('t-kept'))
    expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
    // What the application keeps for the account is shown again, once.
    await waitFor(() => {
      expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
    })
    expect(screen.getByTestId('m-upload')).toHaveTextContent('t-kept.pdf')
    expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft')
  })
})

describe('a submission whose commands wait while the account changes', () => {
  /**
   * The composer of a session whose kept draft holds a file, signed in as `aa`, with the text typed.
   * Native code refuses a command whose mark is no longer the account signed in: the scripted
   * commands that carry a mark do the same, and keep the marks they were made with.
   */
  async function composer() {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    const status = vi.spyOn(port, 'accountStatus')
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
      </AppProvider>
    )
    // The window has read the account once; A signs in, and its status is read.
    await waitFor(() => {
      expect(status).toHaveBeenCalled()
    })
    await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))
    controls.account.set(signedIn('aa'))
    controls.pairedUploads.keep(SESSION, handleOf('t-kept'))
    await waitFor(() => {
      expect(status.mock.calls.length).toBeGreaterThanOrEqual(2)
    })
    await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await waitFor(() => {
      expect(screen.getAllByTestId('m-upload')).toHaveLength(1)
    })
    await person.type(screen.getByRole('textbox', { name: 'Message this session' }), 'read the file')
    const signedInNow = { mark: 'aa' }
    const refusal = { code: 'PERMISSION_DENIED', message: SIGN_IN_AGAIN }
    const setText = port.draftSetText.bind(port)
    const submit = port.composerSubmit.bind(port)
    const read = port.draftCreate.bind(port)
    const marks = { read: [] as (string | undefined)[], setText: [] as (string | undefined)[], submit: [] as (string | undefined)[] }
    const held = { setText: null as (() => void) | null, claim: null as (() => void) | null }
    return {
      port,
      controls,
      person,
      marks,
      held,
      signIn: (mark: string) => {
        signedInNow.mark = mark
        controls.account.set(signedIn(mark))
      },
      /** The next claim of the stored draft waits for the test. */
      holdTheClaim: () => {
        const save = port.deviceDraftSave.bind(port)
        let holding = true
        vi.spyOn(port, 'deviceDraftSave').mockImplementation((request) => {
          if (!holding) return save(request)
          holding = false
          return new Promise((resolve, reject) => {
            held.claim = () => {
              save(request).then(resolve, reject)
            }
          })
        })
      },
      /** The text is set on the draft, and the reply to it waits for the test. */
      holdTheTextsReply: () => {
        vi.spyOn(port, 'draftCreate').mockImplementation((params, subject, mark) => {
          marks.read.push(mark)
          if (mark !== signedInNow.mark) return Promise.reject(refusal)
          return read(params, subject, mark)
        })
        vi.spyOn(port, 'draftSetText').mockImplementation(async (subject, sessionId, edit, mark) => {
          marks.setText.push(mark)
          // eslint-disable-next-line @typescript-eslint/only-throw-error -- native code's refusal is data
          if (mark !== signedInNow.mark) throw refusal
          const answer = await setText(subject, sessionId, edit, mark)
          await new Promise<void>((resolve) => {
            held.setText = resolve
          })
          return answer
        })
        vi.spyOn(port, 'composerSubmit').mockImplementation((params, opening, supersedes, mark) => {
          marks.submit.push(mark)
          if (mark !== signedInNow.mark) return Promise.reject(refusal)
          return submit(params, opening, supersedes, mark)
        })
      },
      /** Both commands are scripted as native code answers them, with no reply held. */
      refusingOtherAccounts: () => {
        vi.spyOn(port, 'draftSetText').mockImplementation((subject, sessionId, edit, mark) => {
          marks.setText.push(mark)
          if (mark !== signedInNow.mark) return Promise.reject(refusal)
          return setText(subject, sessionId, edit, mark)
        })
        vi.spyOn(port, 'composerSubmit').mockImplementation((params, opening, supersedes, mark) => {
          marks.submit.push(mark)
          if (mark !== signedInNow.mark) return Promise.reject(refusal)
          return submit(params, opening, supersedes, mark)
        })
      }
    }
  }

  it('G1a: carries the mark it was pressed under to the command that waited for the claim', async () => {
    const { controls, person, marks, held, signIn, holdTheClaim, refusingOtherAccounts } = await composer()
    refusingOtherAccounts()
    holdTheClaim()
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(held.claim).not.toBeNull()
    })
    // B signs in while the claim waits: the window drops what it held for A.
    signIn('bb')
    expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
    held.claim?.()
    // The command is made once the claim is let go: whatever mark it carries is what is asserted.
    await waitFor(() => {
      expect(marks.setText).toHaveLength(1)
    })
    expect(marks.setText).toEqual(['aa'])
    await tick()
    expect(marks.submit).toEqual([])
    expect(controls.promptParams).toHaveLength(0)
    expect(await screen.findByText(SIGN_IN_AGAIN)).toBeInTheDocument()
    expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue('read the file')
  })

  it('G1b: carries the mark it was pressed under to the command that follows one whose reply waited', async () => {
    const { controls, person, marks, held, signIn, holdTheTextsReply } = await composer()
    holdTheTextsReply()
    await person.click(screen.getByRole('button', { name: /^Send/ }))
    await waitFor(() => {
      expect(held.setText).not.toBeNull()
    })
    signIn('bb')
    expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
    held.setText?.()
    // The read must carry the old mark and fail before the prompt leaves this window.
    await waitFor(() => {
      expect(marks.read).toContain('aa')
    })
    expect(marks.setText).toEqual(['aa'])
    expect(marks.read.at(-1)).toBe('aa')
    expect(marks.submit).toEqual([])
    expect(controls.promptParams).toHaveLength(0)
    expect(await screen.findByText(SIGN_IN_AGAIN)).toBeInTheDocument()
    expect(screen.getByRole('textbox', { name: 'Message this session' })).toHaveValue('read the file')
  })
  for (const action of ['Send', 'Queue'] as const) {
    it(`keeps the account mark through the edit and both draft reads around ${action}`, async () => {
      const { controls, person, port } = await composer()
      const edit = vi.spyOn(port, 'draftSetText')
      const read = vi.spyOn(port, 'draftCreate')
      const submit = vi.spyOn(port, 'composerSubmit')
      const queue = vi.spyOn(port, 'composerQueue')
      if (action === 'Queue' && screen.queryByRole('button', { name: 'Queue' }) === null) {
        await person.click(screen.getByRole('button', { name: 'More ways to send' }))
      }
      await person.click(screen.getByRole('button', { name: action === 'Send' ? /^Send/ : 'Queue' }))
      await waitFor(() => {
        expect(controls.promptParams.length + controls.queuedParams.length).toBe(1)
        expect(read).toHaveBeenCalledTimes(2)
      })
      expect(edit.mock.calls.map((call) => call[3])).toEqual(['aa'])
      expect(read.mock.calls.map((call) => call[2])).toEqual(['aa', 'aa'])
      expect(submit.mock.calls.map((call) => call[3])).toEqual(action === 'Send' ? ['aa'] : [])
      expect(queue.mock.calls.map((call) => call[2])).toEqual(action === 'Queue' ? ['aa'] : [])
      const prompt = action === 'Send' ? submit : queue
      const [confirmed, after] = read.mock.invocationCallOrder
      expect(edit.mock.invocationCallOrder[0]).toBeLessThan(confirmed)
      expect(confirmed).toBeLessThan(prompt.mock.invocationCallOrder[0])
      expect(prompt.mock.invocationCallOrder[0]).toBeLessThan(after)
      const draftId = prompt.mock.calls[0][0].draft_id
      await expect(read.mock.results[0].value).resolves.toMatchObject({ value: { made: true, draftId } })
      await expect(read.mock.results[1].value).resolves.toMatchObject({ value: { made: false, draftId: null } })
    })
  }

})

describe('a stored card, when the list of uploads cannot be read', () => {
  const stored = (id: string): DraftAttachment => ({
    localId: `file-${id}`,
    transferId: id,
    name: `${id}.pdf`,
    byteLen: 10,
    mediaType: 'application/pdf',
    presentedAsImage: false,
    upload: 'uploaded',
    acceptedUpstream: false,
    handle: handleOf(id)
  })

  /** The listed upload of `id`, published. */
  const listed = (id: string): OpenUpload => ({
    key: `listed-${id}`,
    state: 'published',
    sessionId: SESSION,
    fileName: `${id}.pdf`,
    byteLen: 10,
    acknowledgedChunks: 0,
    chunks: 0,
    stage: null,
    handle: handleOf(id),
    said: null
  })

  /** The hook on a composer that holds a stored card of the transfer `id`, whose list cannot be read at first. */
  function composerWith(id: string) {
    const { port, controls } = fakeHost()
    controls.account.set(signedIn('aa'))
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    const listing = vi.spyOn(port, 'uploadsOpen').mockRejectedValue(new Error('not in contact'))
    const add = vi.spyOn(port, 'draftAddAttachment')
    const attachments = [stored(id)]
    const draft = {
      ...startDraft('composer', { sessionId: SESSION, applicationInstanceId: null, agentBindingRevision: null }, 1),
      attachments
    }
    const changes: ((files: readonly DraftAttachment[]) => readonly DraftAttachment[])[] = []
    const wrapper = ({ children }: { children: ReactNode }) => <AppProvider port={port}>{children}</AppProvider>
    const name = vi.fn(() => Promise.resolve({ sessionId: SESSION, sessionEpoch: '1' }))
    const context: { current: ReturnType<typeof useApp> | null } = { current: null }
    /** The session's earlier prompts, as the page says them: the next render reads what this holds. */
    const prompts: { current: readonly PromptOfDraft[] } = { current: [] }
    const { result, rerender } = renderHook(
      ({ busy }: { busy: boolean }) => {
        context.current = useApp()
        return usePairedFiles({
          alreadyApplied: () => false,
          active: true,
          busy,
          prompts: prompts.current,
          holdAction: () => undefined,
          surface: 'ios',
          sessionId: SESSION,
          draft,
          nameSession: name,
          changeFiles: (change) => changes.push(change),
          removed: { current: new Set<string>() }
        })
      },
      { wrapper, initialProps: { busy: false } }
    )
    const app = context.current
    if (app === null) throw new Error('the store was not read')
    const { uploads } = app
    /**
     * Asks for one more reconciliation and waits for it: the one the hook asked for is in the same
     * turn order, so when this has settled, that one has too.
     */
    const reconcile = () =>
      act(async () => {
        await uploads.reconcile(SESSION)
      })
    return { listing, add, attachments, changes, uploads, result, reconcile, controls, rerender, port, name, app, prompts }
  }

  async function withBoundFile() {
    const fixture = composerWith('t-bound')
    await fixture.port.openSession({ sessionId: SESSION, opening: 'before', grantId: null })
    fixture.app.openings.begin(SESSION, 'before', null, 1)
    const host = fixture.controls.pairedUploads
    host.keep(SESSION, handleOf('t-bound'))
    fixture.listing.mockResolvedValue([])
    await fixture.reconcile()
    const key = 'file-t-bound'
    expect(fixture.uploads.snapshot().get(key)?.phase.kind).toBe('bound')
    expect(fixture.uploads.ready(SESSION)).toBe(true)
    return { ...fixture, key, host, end: vi.spyOn(fixture.port, 'draftEnd') }
  }

  it('keeps a restored file when Remove came from an earlier account cycle', async () => {
    const { host, key, result, uploads, end, reconcile } = await withBoundFile()
    const previous = result.current
    await act(async () => { uploads.reset(); await tick() })
    await reconcile()
    expect(uploads.snapshot().get(key)?.phase.kind).toBe('bound')
    await act(async () => { previous.remove(key); await tick() })
    expect(end).not.toHaveBeenCalled()
    expect(host.ended).toEqual([])
    expect(uploads.snapshot().get(key)?.phase.kind).toBe('bound')
  })

  it('keeps a published upload when Remove came from its earlier bound card', async () => {
    const { host, key, result, uploads, end } = await withBoundFile()
    const previous = result.current
    const row = uploads.snapshot().get(key)
    if (!row) throw new Error('missing bound card')
    await act(async () => {
      uploads.forget(key)
      uploads.noteFiles([{ row, bound: false }])
      await tick()
    })
    await act(async () => { previous.remove(key); await tick() })
    expect(uploads.snapshot().get(key)?.phase.kind).toBe('kept')
    expect(end).not.toHaveBeenCalled()
    expect(host.ended).toEqual([])
  })

  it('offers Remove from phone for the prompts that tie the draft, and for none that the host performed', async () => {
    const { host, result, prompts, rerender } = await withBoundFile()
    const draftId = host.kept(SESSION).draftId
    if (!draftId) throw new Error('Missing fixture draft')
    const named: PromptOfDraft = { draftId, files: true, waiting: false, applied: false }
    const nameless: PromptOfDraft = { draftId: null, files: true, waiting: true, applied: false }
    const cases: readonly (readonly [string, readonly PromptOfDraft[], boolean])[] = [
      ['no prompt', [], false],
      ['a prompt that named the draft and was not performed', [named], true],
      ['a prompt that the host performed', [{ ...named, applied: true }], false],
      ['a prompt that named another draft', [{ ...named, draftId: 'another' }], false],
      ['a waiting prompt that names no draft and may carry files', [nameless], true],
      ['a waiting prompt that carries no files', [{ ...nameless, files: false }], false],
      ['a prompt that names no draft and does not wait', [{ ...nameless, waiting: false }], false],
      ['a performed prompt beside one that was not', [{ ...named, applied: true }, named], true]
    ]
    for (const [name, set, offered] of cases) {
      prompts.current = set
      rerender({ busy: false })
      expect(result.current.canRemove, name).toBe(offered)
    }
  })

  for (const action of ['same account', 'new account', 'reset', 'replacement opening'] as const) {
    it(`checks the account and opening after the session lookup (${action})`, async () => {
      const { host, key, result, uploads, end, app, name } = await withBoundFile()
      const mark = vi.spyOn(app.account, 'current', 'get').mockReturnValue('aa')
      name.mockImplementationOnce(async () => {
        if (action === 'new account') mark.mockReturnValue('bb')
        if (action === 'reset') uploads.reset()
        if (action === 'replacement opening') app.openings.begin(SESSION, 'after', null, 2)
        return { sessionId: SESSION, sessionEpoch: '1' }
      })
      name.mockClear()
      await act(async () => { result.current.remove(key); await tick() })
      expect(name).toHaveBeenCalled()
      if (action === 'same account') {
        expect(end).toHaveBeenCalledTimes(1)
        expect(end.mock.calls[0]?.[3]).toBe('aa')
        expect(host.ended).toEqual([SESSION])
      } else {
        expect(end).not.toHaveBeenCalled()
        expect(host.ended).toEqual([])
      }
      mark.mockRestore()
    })
  }

  it('quotes the version from the rendered card even when the same files get a new revision', async () => {
    const { host, key, result, end, reconcile } = await withBoundFile()
    const previous = result.current
    const shown = host.kept(SESSION)
    host.setText(SESSION, 'newer draft')
    await reconcile()
    await act(async () => { previous.remove(key); await tick() })
    expect(end.mock.calls[0]?.[2].expected).toEqual({ draftId: shown.draftId, revision: shown.revision, transferIds: ['t-bound'] })
    expect(host.ended).toEqual([])
    expect(host.textOf(SESSION)).toBe('newer draft')
  })

  for (const difference of ['draft', 'revision', 'unknown revision', 'extra file', 'order'] as const) {
    it(`refuses to end a draft when the displayed list has a different ${difference}`, async () => {
      const { host, port } = await withBoundFile()
      host.keep(SESSION, handleOf('another'))
      const shown = structuredClone(host.kept(SESSION))
      if (!shown.draftId) throw new Error('missing draft')
      const expected = { draftId: shown.draftId, revision: shown.revision, transferIds: ['t-bound', 'another'] }
      if (difference === 'draft') expected.draftId = 'different'
      if (difference === 'revision') expected.revision = '99'
      if (difference === 'unknown revision') expected.revision = null
      if (difference === 'extra file') expected.transferIds.push('extra')
      if (difference === 'order') expected.transferIds.reverse()
      await expect(port.draftEnd({ sessionId: SESSION, sessionEpoch: '1' }, SESSION, { opening: 'before', expected }, 'aa'))
        .rejects.toMatchObject({ code: 'DRAFT_CONFLICT' })
      expect(host.ended).toEqual([])
      expect(host.kept(SESSION)).toEqual(shown)
    })
  }

  it('checks the current busy state even when a bound Remove callback predates the press', async () => {
    const { controls, listing, uploads, result, rerender, reconcile, app, port } = composerWith('t-bound')
    await port.openSession({ sessionId: SESSION, opening: 'before', grantId: null })
    app.openings.begin(SESSION, 'before', null, 1)
    controls.pairedUploads.keep(SESSION, handleOf('t-bound'))
    listing.mockResolvedValue([])
    await reconcile()
    const key = 'file-t-bound'
    const previous = result.current
    expect(uploads.snapshot().get(key)?.phase.kind).toBe('bound')
    rerender({ busy: true })
    await act(async () => {
      previous.remove(key)
      await tick()
    })
    expect(controls.pairedUploads.ended).toEqual([])
    expect(uploads.snapshot().get(key)?.phase.kind).toBe('bound')
    rerender({ busy: false })
    await act(async () => {
      result.current.remove(key)
      await tick()
    })
    expect(controls.pairedUploads.ended).toEqual([SESSION])
    expect(uploads.snapshot().has(key)).toBe(false)
  })

  it('J1: is neither offered nor dropped while the list cannot be read, and is settled by the next list that can be', async () => {
    const { listing, add, attachments, changes, uploads, reconcile } = composerWith('t-stored')
    await reconcile()
    expect(listing).toHaveBeenCalled()
    expect(uploads.snapshot().has('file-t-stored')).toBe(false)
    expect(uploads.ready(SESSION)).toBe(false)
    expect(changes).toHaveLength(0)
    expect(add).not.toHaveBeenCalled()
    // A list that can be read and does not hold the card drops it.
    listing.mockResolvedValue([])
    await reconcile()
    expect(uploads.ready(SESSION)).toBe(true)
    expect(changes).toHaveLength(1)
    expect(changes[0]?.(attachments)).toEqual([])
  })

  it('J1: is kept, to be added, by a list that holds it', async () => {
    const { listing, add, changes, uploads, reconcile } = composerWith('t-stored')
    await reconcile()
    expect(uploads.ready(SESSION)).toBe(false)
    listing.mockResolvedValue([listed('t-stored')])
    await reconcile()
    expect(uploads.ready(SESSION)).toBe(true)
    expect(changes).toHaveLength(0)
    const row = [...uploads.snapshot().values()].find((each) => each.handle?.transfer_id === 't-stored')
    expect(row?.phase.kind).toBe('kept')
    expect(add).not.toHaveBeenCalled()
  })
})

const SIGNED_OUT: AccountView = { state: 'signed_out', outcome: null }

type App = ReturnType<typeof useApp>

/** Hands a test the window's own state, which the screens share: its draft book. */
function Keep({ onApp }: { readonly onApp: (app: App) => void }) {
  const app = useApp()
  useEffect(() => {
    onApp(app)
  })
  return null
}

/** Waits until every read of the account's status that was asked for has answered and was taken in. */
async function settled(status: { readonly mock: { readonly results: readonly { readonly value: unknown }[] } }) {
  await Promise.all(status.mock.results.map((result) => result.value as Promise<unknown>))
  await tick()
}

describe('the host the window was last connected to, as the phone follows the connection', () => {
  /** A file of the earlier sign-in on a composer, sent to the host `environment`. */
  const sentTo = (environment: string): DraftAttachment => ({
    localId: 'sent',
    transferId: 't-sent',
    name: 't-sent.pdf',
    byteLen: 10,
    mediaType: 'application/pdf',
    presentedAsImage: false,
    upload: 'uploaded',
    acceptedUpstream: false,
    handle: { ...handleOf('t-sent'), environment_id: environment }
  })

  it('is the host the connection feed showed, with no session opened: an account change after a reload clears its files', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    controls.account.set(signedIn('aa'))
    const status = vi.spyOn(port, 'accountStatus')
    const kept: { app: App | null } = { app: null }
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
        <Keep
          onApp={(app) => {
            kept.app = app
          }}
        />
      </AppProvider>
    )
    // The page was loaded while native code was already connected to the host: no session is opened.
    await waitFor(() => {
      expect(kept.app).not.toBeNull()
      expect(port.connectionLatest()?.connected).toBe(true)
    })
    await waitFor(() => {
      expect(status).toHaveBeenCalled()
    })
    await settled(status)
    const environment = port.connectionLatest()?.environment_id ?? ''
    kept.app?.drafts.update(SESSION, (draft) => ({ ...draft, attachments: [sentTo(environment)] }))

    controls.account.set(signedIn('bb'))
    expect(await screen.findByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeInTheDocument()
    expect(kept.app?.drafts.draft(SESSION).attachments).toEqual([])
  })

  it('is the host last connected to: a move to a host that answers to no organisation, with no session open, leaves a sign-out nothing to clear', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation: true })
    controls.account.set(signedIn('aa'))
    const status = vi.spyOn(port, 'accountStatus')
    const kept: { app: App | null } = { app: null }
    render(
      <AppProvider port={port} uploadPollMs={10}>
        <MobileApp surface="ios" storage={null} />
        <Keep
          onApp={(app) => {
            kept.app = app
          }}
        />
      </AppProvider>
    )
    const person = userEvent.setup({ applyAccept: false })
    await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
    await openRow(person)
    await attachControl()
    await waitFor(() => {
      expect(status).toHaveBeenCalled()
    })
    await settled(status)
    const environment = port.connectionLatest()?.environment_id ?? ''
    kept.app?.drafts.update(SESSION, (draft) => ({ ...draft, attachments: [sentTo(environment)] }))

    // The person leaves the session by its way back and goes to the Hosts tab, which has no screen of its
    // own that listens to the connection, and the phone moves to a host that answers to no organisation.
    await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    await person.click(await screen.findByRole('button', { name: /^Computers/ }))
    controls.reachAsPhone({ rights: RIGHTS, organisation: false })
    await waitFor(() => {
      expect(port.connectionLatest()?.organisation).toBe(false)
    })
    await tick()

    controls.account.set(SIGNED_OUT)
    await settled(status)
    expect(screen.queryByText(FILES_OF_EARLIER_SIGN_IN_REMOVED)).toBeNull()
    expect(kept.app?.drafts.draft(SESSION).attachments).toHaveLength(1)
  })
})

describe('paired account cache', () => {
  const subject = { sessionId: SESSION, sessionEpoch: '1' }
  const empty = { made: false, draftId: null, revision: null, attachments: [], discardPending: false, discardUnknown: false, submittedActionId: null, submittedLocalId: null }
  const denied = { code: 'PERMISSION_DENIED', message: SIGN_IN_AGAIN }

  function fixture(organisation = true) {
    const { port, controls } = fakeHost()
    controls.reachAsPhone({ rights: RIGHTS, organisation })
    const select = (mark: string) => controls.account.set(signedIn(mark))
    select('aa')
    const upload = (key: string, mark: string) =>
      port.attachmentUploadBytes({ name: key + '.png', bytes: new Uint8Array([1, 2, 3]) }, subject, key, mark)
    const publish = (key: string, mark: string) => {
      const pending = upload(key, mark)
      controls.pairedUploads.finish(key)
      return pending
    }
    const bind = (handle: AttachmentHandle, mark: string) => port.draftAddAttachment({
      session_id: SESSION, text: 'pasted ' + handle.original_file_name, transfer_id: handle.transfer_id,
      contribution: attachContribution(handle)
    }, subject, mark)
    const read = async (mark: string) => (await port.draftCreate({
      environment_id: (await port.connectionState()).environment_id, device_id: null,
      session_id: SESSION, application_instance_id: null, text: ''
    }, subject, mark)).value
    const paste = async (key: string, mark: string) => {
      const handle = await publish(key, mark)
      await bind(handle, mark)
      const { draftId, revision } = controls.pairedUploads.kept(SESSION)
      if (!draftId || !revision) throw new Error('Missing pasted draft')
      const expected = { draftId, revision, transferIds: [handle.transfer_id] }
      return { handle, expected, view: { made: true, draftId, revision, attachments: [{ handle }], discardPending: false, discardUnknown: false, submittedActionId: null, submittedLocalId: null } }
    }
    return { port, controls, select, upload, publish, paste, bind, read }
  }

  it('keeps cached and late uploads under their original marks across A B A', async () => {
    const { port, controls, select, upload, publish } = fixture()
    const restored = handleOf('earlier-a')
    controls.pairedUploads.leave([{
      key: 'restored-a', state: 'published', sessionId: SESSION, fileName: restored.original_file_name,
      byteLen: 10, acknowledgedChunks: 1, chunks: 1, stage: 'published', handle: restored, said: null
    }])
    const cached = await publish('cached-a', 'aa')
    const earlier = upload('late-a', 'aa')
    controls.pairedUploads.pause('late-a')
    expect((await port.uploadsOpen('aa')).map((row) => row.key)).toEqual(['late-a', 'restored-a', 'cached-a'])
    select('bb')
    await expect(port.uploadsOpen('aa')).rejects.toMatchObject(denied)
    await expect(port.uploadsOpen()).rejects.toMatchObject(denied)
    expect(await port.uploadsOpen('bb')).toEqual([])
    const current = await publish('cached-b', 'bb')
    controls.pairedUploads.finish('late-a')
    const late = await earlier
    expect((await port.uploadsOpen('bb')).map((row) => row.handle)).toEqual([current])
    select('aa')
    expect((await port.uploadsOpen('aa')).map((row) => row.handle)).toEqual([restored, cached, late])
    await expect(port.uploadCancel('cached-b', 'aa')).rejects.toMatchObject({ code: 'INVALID_ARGUMENT' })
  })

  it('restores only the current draft and its pasted file across A B A', async () => {
    const { controls, select, paste, read } = fixture()
    const a = await paste('a', 'aa')
    expect(await read('aa')).toEqual(a.view)
    select('bb')
    expect(await read('bb'), 'B read the draft of A').toEqual(empty)
    expect(controls.pairedUploads.textOf(SESSION)).toBeNull()
    const b = await paste('b', 'bb')
    expect(b.expected.draftId).not.toBe(a.expected.draftId)
    expect(await read('bb')).toEqual(b.view)
    select('aa')
    expect(await read('aa')).toEqual(a.view)
    expect(controls.pairedUploads.textOf(SESSION)).toBe('pasted a.png')
    expect(controls.pairedUploads.ended).toEqual([])
  })

  it('reconciles pasted composer cards against each account without a mocked list', async () => {
    const { port, controls, select, paste } = fixture()
    const a = await paste('first', 'aa')
    select('bb')
    const b = await paste('second', 'bb')
    const cards = [a, b].map(({ handle }): DraftAttachment => ({
      localId: 'pasted-' + handle.transfer_id, transferId: handle.transfer_id, name: handle.original_file_name,
      byteLen: 3, mediaType: 'image/png', presentedAsImage: true, upload: 'uploaded', acceptedUpstream: false, handle
    }))
    const wrapper = ({ children }: { children: ReactNode }) => <AppProvider port={port}>{children}</AppProvider>
    for (const [mark, own] of [['aa', a], ['bb', b], ['aa', a]] as const) {
      select(mark)
      let files: readonly DraftAttachment[] = cards
      const draft = { ...startDraft('composer', { sessionId: SESSION, applicationInstanceId: null, agentBindingRevision: null }, 1), attachments: cards }
      const view = renderHook(({ active }: { active: boolean }) => {
        const app = useApp()
        usePairedFiles({
          alreadyApplied: () => false,
          active, surface: 'ios', busy: false, prompts: [], holdAction: () => undefined, sessionId: SESSION, draft, nameSession: () => Promise.resolve(subject),
          removed: { current: new Set<string>() }, changeFiles: (change) => { files = change(files) }
        })
        return app
      }, { wrapper, initialProps: { active: false } })
      await waitFor(() => expect(view.result.current.account.current).toBe(mark))
      view.rerender({ active: true })
      await act(async () => { await view.result.current.uploads.reconcile(SESSION) })
      expect(files.map((card) => card.handle), 'foreign pasted card survived reconciliation').toEqual([own.handle])
      expect([...view.result.current.uploads.snapshot().values()].map((row) => row.handle)).toEqual([own.handle])
      view.unmount()
    }
    expect(controls.pairedUploads.ended).toEqual([])
    expect(controls.submissions).toBe(0)
  })

  it('rejects a foreign transfer even with the current mark', async () => {
    const { port, select, publish, bind, read } = fixture()
    const a = await publish('held', 'aa')
    select('bb')
    const refusal: unknown = await bind(a, 'bb').then(() => null, (reason: unknown) => reason)
    expect(refusal, 'B bound the cached handle of A').toEqual(expect.objectContaining({ code: 'PERMISSION_DENIED' }))
    expect(await read('bb')).toEqual(empty)
    select('aa')
    expect((await port.uploadsOpen('aa')).map((row) => row.handle)).toEqual([a])
    await bind(a, 'aa')
    expect(await port.uploadsOpen('aa')).toEqual([])
  })

  it('keeps device files shared on a plain host', async () => {
    const { port, select, paste, publish, read } = fixture(false)
    const a = await paste('first', 'aa')
    const other = await publish('open', 'aa')
    select('bb')
    expect(await read('bb')).toEqual(a.view)
    expect((await port.uploadsOpen('bb')).map((row) => row.handle)).toEqual([other])
    const opening = 'shared'
    await port.openSession({ sessionId: SESSION, opening, grantId: null })
    await port.draftEnd(subject, SESSION, { opening, expected: a.expected }, 'bb')
    select('aa')
    expect(await read('aa')).toEqual(empty)
  })

  let presses = 0
  const nextPress = () => `local:${SESSION}:${++presses}-test`

  async function promptFor(port: ReturnType<typeof fakeHost>['port'], expected: { draftId: string; revision: string; transferIds: string[] }) {
    const agent = (await port.sessionAgents(SESSION)).instances.instances.find((item) => item.ended_at === null)
    if (!agent) throw new Error('Missing scripted agent')
    const targetId = { session_id: SESSION, application_instance_id: agent.application_instance_id }
    const { binding } = await port.agentCapabilities({ subject: targetId })
    const target = { subject: targetId, binding_revision: binding.binding_revision }
    return { target, draft_id: expected.draftId, expected, text: null, localId: nextPress() }
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const state of ['unchanged', 'edited', 'extended', 'received', 'unconfirmed', 'replacement', 'applied receipt'] as const) {
      it(`settles a delayed ${action} against the original draft only: ${state}`, async () => {
        const { port, controls, paste, bind, read } = fixture()
        const { expected, view, handle: original } = await paste('first', 'aa')
        const prompt = await promptFor(port, expected)
        if (state === 'applied receipt') {
          const perform = controls.records.prompt.bind(controls.records)
          vi.spyOn(controls.records, 'prompt').mockImplementationOnce((params, queued) => {
            const answer = perform(params, queued)
            const actionId = '8a7b6c50-22bb-4c3d-8e4f-000000000303'
            return {
              ...answer,
              action_id: actionId,
              value: null,
              receipt: {
                action_id: actionId, actor_id: 'device-1', state: 'applied', revision: '1',
                method: queued ? 'agent.prompt.queue' : 'agent.prompt.submit', method_version: 1,
                payload_digest: '0'.repeat(64), error: null, reason: null,
                accepted_deadline_ms: null, updated_at_ms: '0'
              }
            }
          })
        }
        if (state === 'received') controls.holdSendsAsReceived()
        if (state === 'unconfirmed') controls.leaveNextSendUnconfirmed()
        const held = controls.holdMutation()
        const pending = action === 'Send'
          ? port.composerSubmit(prompt, undefined, undefined, 'aa')
          : port.composerQueue(prompt, undefined, 'aa')
        const next = { ...view, attachments: [...view.attachments] }
        const submitted = controls.pairedUploads.kept(SESSION).submittedActionId
        try {
          expect(held.count).toBe(1)
          expect(submitted).toEqual(expect.any(String))
          if (state === 'edited') {
            const edit = await port.draftSetText(subject, SESSION, { expected, text: 'later' }, 'aa')
            expect(edit.revision).not.toBe(expected.revision)
            next.revision = edit.revision
          } else if (state === 'extended') {
            // Change the files independently of the revision.
            const handle = handleOf('second')
            controls.pairedUploads.keep(SESSION, handle)
            next.attachments.push({ handle })
          } else if (state === 'replacement') {
            // Reuse the file and revision so only the draft ID changes.
            controls.pairedUploads.sent(SESSION)
            await bind(original, 'aa')
            const replacement = controls.pairedUploads.kept(SESSION)
            if (!replacement.draftId) throw new Error('Missing replacement draft')
            expect(replacement.draftId).not.toBe(expected.draftId)
            next.draftId = replacement.draftId
          }
          const changed = state === 'edited' || state === 'extended' || state === 'replacement'
          expect(await read('aa')).toEqual({ ...next, submittedActionId: changed ? null : submitted, submittedLocalId: changed ? null : prompt.localId })
        } finally {
          held.release()
        }
        const answer = await pending
        if (state === 'received') expect(answer.receipt?.state).toBe('received')
        else if (state === 'unconfirmed') expect(answer).toMatchObject({ value: null, receipt: null })
        else if (state === 'applied receipt') {
          expect(answer).toMatchObject({ value: null, receipt: { state: 'applied' } })
        } else expect(answer.value).not.toBeNull()
        const released = state === 'unchanged' || state === 'applied receipt'
        const marked = state === 'received' || state === 'unconfirmed'
        if (marked) expect(answer.action_id).toBe(submitted)
        expect(await read('aa'), 'draft after the delayed reply').toEqual(
          released ? empty : { ...next, submittedActionId: marked ? answer.action_id : null, submittedLocalId: marked ? prompt.localId : null }
        )
      })
    }
  }

  for (const action of ['Send', 'Queue'] as const) {
    for (const change of ['other account', 'later action', 'replacement', 'edited', 'order'] as const) {
      it(`preserves a different draft on a late ${action} receipt after ${change}`, async () => {
        const { controls, port, paste, read, select } = fixture()
        const initial = await paste('first', 'aa')
        const host = controls.pairedUploads
        const expected = { ...initial.expected }
        if (change === 'order') {
          const second = await paste('second', 'aa')
          expected.revision = second.expected.revision
          expected.transferIds = [...expected.transferIds, second.handle.transfer_id]
        }
        const send = async () => {
          const press = await promptFor(port, expected)
          controls.leaveNextSendUnconfirmed()
          const response = action === 'Send' ? await port.composerSubmit(press, undefined, undefined, 'aa')
            : await port.composerQueue(press, undefined, 'aa')
          if (!response.action_id) throw new Error('Missing action')
          expect(host.kept(SESSION).submittedActionId).toBe(response.action_id)
          return response.action_id
        }
        const actionId = await send()
        if (change === 'replacement') {
          host.sent(SESSION)
          await paste('new draft', 'aa')
        }
        if (change === 'later action') expect(await send()).not.toBe(actionId)
        if (change === 'edited') host.setText(SESSION, 'newer note')
        if (change === 'order') host.kept(SESSION).attachments.reverse()
        if (change === 'other account') {
          select('bb')
          await paste('other owner', 'bb')
        }
        const key = change === 'other account' ? 'bb' : 'aa'
        const before = structuredClone(await read(key))
        expect(host.kept(SESSION).submittedActionId).not.toBe(actionId)
        controls.readReceiptsAs('applied')
        const later = await port.actionRead({ action_id: actionId, session_id: SESSION })
        expect(later.receipt.state).toBe('applied')
        expect(await read(key)).toEqual(before)
        expect(controls.submissions).toBe(change === 'later action' ? 2 : 1)
      })
    }
  }

  for (const action of ['Send', 'Queue'] as const) {
    it(`records only the latest ${action} before the original reply returns`, async () => {
      const { controls, port, paste } = fixture()
      const { expected } = await paste('one', 'aa')
      const firstPress = await promptFor(port, expected)
      const host = controls.pairedUploads
      const waiting = controls.holdMutation()
      const submit = (params: typeof firstPress) => {
        controls.leaveNextSendUnconfirmed()
        return action === 'Send' ? port.composerSubmit(params, undefined, undefined, 'aa') :
          port.composerQueue(params, undefined, 'aa')
      }
      const first = submit(firstPress)
      const earlier = host.kept(SESSION).submittedActionId
      expect(host.kept(SESSION).submittedLocalId).toBe(firstPress.localId)
      const next = { ...firstPress, localId: nextPress() }
      const second = submit(next)
      const current = host.kept(SESSION).submittedActionId
      expect(host.kept(SESSION).submittedLocalId).toBe(next.localId)
      waiting.release()
      if (!earlier || !current) throw new Error('Missing action while the answer was held')
      expect(earlier).not.toBe(current)
      expect((await first).action_id).toBe(earlier)
      expect((await second).action_id).toBe(current)
      controls.readReceiptsAs('applied', 'applied')
      await port.actionRead({ action_id: earlier, session_id: SESSION })
      expect(host.kept(SESSION).submittedActionId).toBe(current)
      await port.actionRead({ action_id: current, session_id: SESSION })
      expect(host.kept(SESSION).submittedActionId).toBe(current)
      await port.actionRead({ action_id: current, session_id: SESSION }, undefined, 'pairedDraft')
      expect(host.kept(SESSION)).toEqual(empty)
      expect(controls.submissions).toBe(2)
    })
  }

  async function checkOriginalOwner(action: 'Send' | 'Queue') {
    const { port, controls, select, paste, read } = fixture()
    const a = await paste('earlier', 'aa')
    const prompt = await promptFor(port, a.expected)
    const held = controls.holdMutation()
    const pending = action === 'Send'
      ? port.composerSubmit(prompt, undefined, undefined, 'aa')
      : port.composerQueue(prompt, undefined, 'aa')
    expect(held.count).toBe(1)
    select('bb')
    const b = await paste('current', 'bb')
    held.release()
    expect((await pending).value).not.toBeNull()
    expect(await read('bb'), 'late answer removed the current draft').toEqual(b.view)
    select('aa')
    expect(await read('aa')).toEqual(empty)
  }

  it('applies a delayed answer to the original owner alone', () => checkOriginalOwner('Send'))
  it('applies a delayed Queue answer to the original owner alone', () => checkOriginalOwner('Queue'))

  for (const operation of ['read', 'upload', 'cancel', 'bind', 'edit', 'clear', 'review', 'send', 'queue'] as const) {
    it('refuses a stale account mark before ' + operation, async () => {
      const { port, controls, select, paste, publish, read, upload, bind } = fixture()
      const a = await paste('original', 'aa')
      const other = await publish('pending', 'aa')
      select('bb')
      const prompt = await promptFor(port, a.expected)
      const command = () => {
        switch (operation) {
          case 'read': return read('aa')
          case 'upload': {
            const pending = upload('stale', 'aa')
            if (controls.pairedUploads.started.some((row) => row.key === 'stale')) controls.pairedUploads.finish('stale')
            return pending
          }
          case 'cancel': return port.uploadCancel('pending', 'aa')
          case 'bind': return bind(other, 'aa')
          case 'edit': return port.draftSetText(subject, SESSION, { text: 'stale', expected: a.expected }, 'aa')
          case 'clear': return port.draftEnd(subject, SESSION, { opening: 'prior', expected: a.expected }, 'aa')
          case 'review': return port.draftRead(subject, SESSION, { opening: 'prior', expected: a.expected }, 'aa')
          case 'send': return port.composerSubmit(prompt, undefined, undefined, 'aa')
          case 'queue': return port.composerQueue(prompt, undefined, 'aa')
        }
      }
      const refusal: unknown = await command().then(() => null, (reason: unknown) => reason)
      expect(refusal, 'stale mark reached ' + operation).toEqual(expect.objectContaining(denied))
      expect(await read('bb')).toEqual(empty)
      expect(await port.uploadsOpen('bb')).toEqual([])
      select('aa')
      expect(await read('aa')).toEqual(a.view)
      expect(controls.pairedUploads.textOf(SESSION)).toBe('pasted original.png')
      expect((await port.uploadsOpen('aa')).map((row) => row.handle)).toEqual([other])
      expect(controls.pairedUploads.started).toHaveLength(2)
      expect(controls.pairedUploads.binds).toHaveLength(1)
      expect(controls.pairedUploads.cancels).toEqual([])
      expect(controls.pairedUploads.texts).toEqual([])
      expect(controls.pairedUploads.ended).toEqual([])
      expect(controls.submissions).toBe(0)
    })
  }
})
