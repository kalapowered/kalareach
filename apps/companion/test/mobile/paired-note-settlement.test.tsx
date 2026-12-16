import { act, cleanup, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, expect, it, vi } from 'vitest'
import { createRef, useImperativeHandle, type Ref } from 'react'
import { AppProvider, useApp } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { deviceStore, SUBMISSIONS_KEY, writeRecord } from '../../src/mobile/model/store'
import { restore } from '../../src/mobile/model/lifecycle'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const NOTE = 'Check this report.'
afterEach(() => {
  cleanup()
  localStorage.removeItem(SUBMISSIONS_KEY)
  localStorage.removeItem('kr.mobile.run')
})

const field = () => screen.getByRole('textbox', { name: 'Message this session' })
const send = () => screen.getByRole('button', { name: 'Send' })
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
  if (storesRef.current === null) throw new Error('the stores were not read')
  return { person, ...storesRef.current }
}


const saved = () => restore(deviceStore(localStorage)).submissions
const timeout = { timeout: 3000 }

function hold() {
  let release = () => {}
  const waiting = new Promise<void>(resolve => { release = resolve })
  return { release, waiting }
}

async function composer() {
  const { port, controls } = fakeHost()
  controls.reachAsPhone({ rights: ['session.view', 'agent.prompt', 'files.upload'] })
  const host = controls.pairedUploads
  controls.pairedUploads.keep(SESSION, {
    transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000801', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
    original_file_name: 'report.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: SESSION,
    declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
    published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
  })

  const mount = () => mountPhone(port, 'ios', localStorage)
  const stores = await mount()
  await waitFor(() => expect(screen.getByTestId('upload-line')).toHaveTextContent('Added to this draft'), timeout)
  await stores.person.type(field(), NOTE)
  await stores.drafts.settled()
  const lookup = port.actionRead.bind(port)
  const read = vi.spyOn(port, 'actionRead')
  const submit = vi.spyOn(port, 'composerSubmit')
  const end = vi.spyOn(port, 'draftEnd')
  const once = () => {
    expect(controls.submissions).toBe(1)
    expect(submit).toHaveBeenCalledTimes(1)
    expect(end).not.toHaveBeenCalled()
    expect(host.ended).toEqual([])
  }
  return { controls, host, port, mount, person: stores.person, stores, read, lookup, once }
}

for (const mode of ['direct', 'delayed'] as const) {
  for (const visit of ['refresh', 'reopen', 'restart', 'edit'] as const) {
    it(`settles the exact note after a failed ${mode} removal read on ${visit}`, async () => {
      const { controls, host, port, mount, person, stores, read, once } = await composer()
      const first = hold()
      const later = hold()
      const create = port.draftCreate.bind(port)
      let attempts = 0
      vi.spyOn(port, 'draftCreate').mockImplementation(async (...args) => {
        const reply = await create(...args)
        if (controls.submissions === 1 && !host.kept(SESSION).made) {
          attempts++
          if (attempts === 1) {
            await first.waiting
            throw new Error('First read unavailable')
          }
          await later.waiting
        }
        return reply
      })
      if (mode === 'delayed') controls.leaveNextSendUnconfirmed()
      let current = stores
      try {
        await person.click(send())
        if (mode === 'delayed') {
          await waitFor(() => expect(read).toHaveBeenCalled(), timeout)
          controls.readReceiptsAs('applied')
          act(() => { document.dispatchEvent(new Event('visibilitychange')) })
        }
        await waitFor(() => expect(attempts).toBe(1), timeout)
        expect(host.kept(SESSION).made).toBe(false)
        await act(async () => { first.release(); await first.waiting })
        await waitFor(() => expect(attempts).toBeGreaterThan(1), timeout)
        expect(field()).toHaveValue(NOTE)
        if (visit === 'edit') await person.type(field(), ' Later.')
        if (visit === 'reopen' || visit === 'restart') {
          await stores.drafts.settled()
          await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
          await waitFor(() => expect(controls.standings.tokenOf(SESSION)).toBeUndefined(), timeout)
          if (visit === 'restart') cleanup()
          await act(async () => { later.release(); await later.waiting })
          expect(controls.drafts.all().map(row => row.text)).toContain(NOTE)
          if (visit === 'restart') current = await mount()
          else await openRow(person)
        }
      } finally {
        first.release()
        await act(async () => { later.release(); await later.waiting })
      }
      await waitFor(() => expect(current.uploads.ready(SESSION)).toBe(true), timeout)
      await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull(), timeout)
      const expected = visit === 'edit' ? NOTE + ' Later.' : ''
      await waitFor(() => expect(field()).toHaveValue(expected), timeout)
      await current.drafts.settled()
      expect(controls.drafts.all().map(row => row.text)).toEqual(expected ? [expected] : [])
      expect(saved()).toEqual([])
      once()
    }, 20_000)
  }
}

for (const shape of ['no shown', 'no files', 'zero', 'null', 'string'] as const) {
  it(`keeps the marked note when the receipt precedes restoration with ${shape}`, async () => {
    const { controls, host, port, mount, person, stores, once } = await composer()
    controls.leaveNextSendUnconfirmed()
    await person.click(send())
    await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(0), timeout)
    await stores.drafts.settled()
    const [row] = saved()
    if (!row?.pairedDraft || !row.actionId) throw new Error('Missing sent note')
    const original = host.kept(SESSION)
    expect(original.submittedActionId).toBe(row.actionId)
    cleanup()
    const shown = shape === 'no shown' ? undefined : {
      ...row.shown, files: shape === 'no files' ? undefined : shape === 'zero' ? 0 : shape === 'null' ? null : 'false'
    }
    writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [{ ...row, shown }])
    const retirement = vi.spyOn(host, 'settlePrompt').mockImplementation(() => undefined)
    const first = hold()
    const create = port.draftCreate.bind(port)
    const reads = vi.spyOn(port, 'draftCreate').mockImplementation(async (...args) => {
      await first.waiting
      return create(...args)
    })
    controls.readReceiptsAs('applied')
    const current = await mount()
    try {
      await waitFor(() => expect(retirement).toHaveBeenCalledWith(SESSION, row.actionId, true), timeout)
      await waitFor(() => expect(reads).toHaveBeenCalled(), timeout)
      expect(current.uploads.ready(SESSION)).toBe(false)
    } finally {
      await act(async () => { first.release(); await first.waiting })
    }
    await waitFor(() => expect(current.uploads.ready(SESSION)).toBe(true), timeout)
    await current.drafts.settled()
    expect(host.kept(SESSION)).toEqual(original)
    expect(field()).toHaveValue(NOTE)
    expect(controls.drafts.all().map(item => item.text)).toEqual([NOTE])
    expect(send()).toBeDisabled()
    expect(await screen.findByRole('button', { name: 'Check draft files' }, timeout)).toBeEnabled()
    once()
  }, 20_000)
}

for (const during of ['away', 'offline'] as const) {
  it(`reconciles a direct result received while ${during}`, async () => {
    const { controls, host, person, stores, once } = await composer()
    const held = controls.holdMutation()
    try {
      await person.click(send())
      await waitFor(() => expect(held.count).toBe(1), timeout)
      if (during === 'away') {
        await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
        await waitFor(() => expect(controls.standings.tokenOf(SESSION)).toBeUndefined(), timeout)
      } else await act(async () => { controls.setConnected(false) })
    } finally {
      await act(async () => { held.release() })
    }
    await waitFor(() => expect(host.kept(SESSION).made).toBe(false), timeout)
    await stores.drafts.settled()
    expect(controls.drafts.all().map(row => row.text)).toContain(NOTE)
    if (during === 'away') await openRow(person)
    else await act(async () => { controls.setConnected(true) })
    await waitFor(() => expect(field()).toHaveValue(''), timeout)
    await stores.drafts.settled()
    expect(controls.drafts.all()).toEqual([])
    expect(screen.queryByTestId('m-upload')).toBeNull()
    expect(saved()).toEqual([])
    once()
  }, 20_000)
}

it('leaves between receipt confirmation and the first draft response', async () => {
  const { controls, host, person, stores, port, read, once } = await composer()
  controls.leaveNextSendUnconfirmed()
  await person.click(send())
  await waitFor(() => expect(read).toHaveBeenCalled(), timeout)
  const gate = hold()
  const create = port.draftCreate.bind(port)
  const checking = vi.spyOn(port, 'draftCreate').mockImplementationOnce(async (...args) => {
    const answer = await create(...args)
    await gate.waiting
    return answer
  })
  try {
    controls.readReceiptsAs('applied')
    act(() => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(checking).toHaveBeenCalled(), timeout)
    expect(host.kept(SESSION).made).toBe(false)
    await person.click(screen.getByRole('button', { name: /^Back to sessions/ }))
    await waitFor(() => expect(controls.standings.tokenOf(SESSION)).toBeUndefined(), timeout)
  } finally {
    await act(async () => { gate.release(); await gate.waiting })
  }
  await stores.drafts.settled()
  expect(controls.drafts.all().map(row => row.text)).toEqual([NOTE])
  await openRow(person)
  await waitFor(() => expect(field()).toHaveValue(''), timeout)
  await stores.drafts.settled()
  expect(controls.drafts.all()).toEqual([])
  expect(saved()).toEqual([])
  once()
}, 20_000)

it('reports the applied marker without claiming the independent note', async () => {
  const { controls, host, person, stores, mount, once } = await composer()
  controls.leaveNextSendUnconfirmed()
  await person.click(send())
  await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(0), timeout)
  await stores.drafts.settled()
  cleanup()
  localStorage.removeItem(SUBMISSIONS_KEY)
  controls.readReceiptsAs('applied')
  const next = await mount()
  await waitFor(() => expect(host.kept(SESSION).made).toBe(false), timeout)
  await waitFor(() => expect(screen.queryByTestId('m-upload')).toBeNull(), timeout)
  await next.drafts.settled()
  expect(field()).toHaveValue(NOTE)
  expect(controls.drafts.all().map(row => row.text)).toEqual([NOTE])
  expect(document.querySelector('.toast .toast-text')).toHaveTextContent(
    'The host applied the earlier prompt. Check the saved text before sending it again.'
  )
  once()
}, 20_000)

for (const copy of ['replacement', 'later bind'] as const) {
  it(`distinguishes a ${copy} after the first read fails`, async () => {
    const { controls, host, port, person, stores, read: receipt, lookup, once } = await composer()
    controls.leaveNextSendUnconfirmed()
    await person.click(send())
    await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(0), timeout)
    await stores.drafts.settled()
    const first = host.kept(SESSION)
    const apply = () => {
      controls.readReceiptsAs('applied')
      act(() => { document.dispatchEvent(new Event('visibilitychange')) })
    }
    // Verify before the replacement takes the slot. Hold only the reply to the page.
    const gate = hold()
    if (copy === 'replacement') {
      receipt.mockImplementationOnce(async (...args) => {
        const result = await lookup(...args)
        await gate.waiting
        return result
      })
      apply()
      await waitFor(() => expect(host.delivery(SESSION)).toMatchObject({
        retired: true, actionId: first.submittedActionId
      }), timeout)
      expect(receipt.mock.calls.at(-1)?.[2]).toBe('pairedDraft')
    }
    host.keep(SESSION, {
      transfer_id: '8a7b6c50-22bb-4c3d-8e4f-000000000802', environment_id: '3f1a2c40-11aa-4b2c-9d3e-000000000001',
      original_file_name: 'next.pdf', byte_len: '1024', content_digest: 'a'.repeat(43), session_id: SESSION,
      declared_media_type: 'application/pdf', presented_as_image: false, preview: null,
      published_at_ms: '1', expires_at_ms: '4102444800000', submitted: false
    })
    host.setText(SESSION, NOTE)
    const next = structuredClone(host.kept(SESSION))
    expect(next.draftId === first.draftId).toBe(copy === 'later bind')
    expect(next.submittedActionId).toBeNull()
    const read = vi.spyOn(port, 'draftCreate').mockRejectedValueOnce(new Error('First read unavailable'))
    if (copy === 'replacement') {
      expect(host.delivery(SESSION)).toBeUndefined()
      await act(async () => { gate.release(); await gate.waiting })
    } else apply()
    await waitFor(() => expect(read.mock.calls.length).toBeGreaterThan(1), timeout)
    await waitFor(() => expect(stores.uploads.ready(SESSION)).toBe(true), timeout)
    await stores.drafts.settled()
    expect(field()).toHaveValue(copy === 'replacement' ? NOTE : '')
    expect(host.kept(SESSION)).toEqual(next)
    expect(screen.getAllByTestId('m-upload')).toHaveLength(next.attachments.length)
    if (copy === 'replacement') {
      expect(send()).toBeDisabled()
      expect(screen.getByRole('button', { name: 'Check draft files' })).toBeEnabled()
    }
    once()
  }, 20_000)
}

for (const proof of ['missing', 'mismatched'] as const) {
  it(`keeps the note and reports delivery after restart with ${proof} binding proof`, async () => {
    const { controls, host, person, stores, mount, once } = await composer()
    controls.leaveNextSendUnconfirmed()
    await person.click(send())
    await waitFor(() => expect(controls.readActions.length).toBeGreaterThan(0), timeout)
    await stores.drafts.settled()
    const [row] = saved()
    if (!row?.pairedDraft || !row.actionId) throw new Error('Missing sent note')
    cleanup()
    const pairedDraft = proof === 'missing' ? undefined : {
      ...row.pairedDraft, noteId: '8a7b6c50-22bb-4c3d-8e4f-000000000999'
    }
    writeRecord(deviceStore(localStorage), SUBMISSIONS_KEY, [{ ...row, pairedDraft }])
    expect(saved()[0]?.pairedDraft).toBeUndefined()
    controls.readReceiptsAs('applied')
    const next = await mount()
    await waitFor(() => expect(host.kept(SESSION).made).toBe(false), timeout)
    await waitFor(() => expect(next.uploads.ready(SESSION)).toBe(true), timeout)
    await waitFor(() => expect(saved()).toEqual([]), timeout)
    await next.drafts.settled()
    expect(controls.readActions.at(-1)).toBe(row.actionId)
    expect(screen.queryByTestId('m-upload')).toBeNull()
    expect(field()).toHaveValue(NOTE)
    expect(controls.drafts.all().map(item => [item.id, item.text])).toEqual([[row.storedDraftId, NOTE]])
    expect(document.querySelector('.toast .toast-text')).toHaveTextContent(
      'The host applied the earlier prompt. Check the saved text before sending it again.'
    )
    once()
  }, 20_000)
}
