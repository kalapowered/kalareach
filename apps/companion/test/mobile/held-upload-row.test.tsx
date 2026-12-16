import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { UploadRowView } from '../../src/mobile/components/upload-row'
import { anyFileInput, attachControl } from './attach'
import { openRow } from './open-row'

const SESSION = '8a7b6c50-22bb-4c3d-8e4f-000000000101'

afterEach(cleanup)

describe('a held upload row action', () => {
  for (const by of ['pointer', 'Space'] as const) {
    it('keeps both files when the next bind finishes under Remove by ' + by, async () => {
      const { port, controls } = fakeHost()
      controls.reachAsPhone({ rights: ['session.view', 'files.upload', 'agent.prompt', 'terminal.input'] })
      const host = controls.pairedUploads
      const end = vi.spyOn(port, 'draftEnd')
      const read = vi.spyOn(port, 'draftRead')
      render(<AppProvider port={port} uploadPollMs={10}><MobileApp surface="ios" storage={null} /></AppProvider>)
      const person = userEvent.setup({ applyAccept: false })
      await person.click(await screen.findByRole('button', { name: /^Sessions/ }))
      await openRow(person)
      await attachControl()
      const pick = async (name: string, count: number) => {
        const file = new File([new Uint8Array(12)], name, { type: 'application/pdf' })
        if (typeof file.arrayBuffer !== 'function') {
          Object.defineProperty(file, 'arrayBuffer', { value: () => Promise.resolve(new ArrayBuffer(12)) })
        }
        await person.upload(anyFileInput(), file)
        await waitFor(() => expect(host.started).toHaveLength(count))
        const started = host.started[count - 1]
        if (!started) throw new Error('no upload')
        act(() => { host.finish(started.key) })
      }
      await pick('one.pdf', 1)
      const remove = await screen.findByRole('button', { name: 'Remove one.pdf from this draft' })
      const before = host.kept(SESSION)
      expect(before.revision).toBe('2')
      const bind = port.draftAddAttachment.bind(port)
      let finish: () => void = () => undefined
      const wait = new Promise<void>((resolve) => { finish = resolve })
      const delayed = vi.spyOn(port, 'draftAddAttachment').mockImplementationOnce(async (...args) => {
        await wait
        return bind(...args)
      })
      try {
        await pick('two.pdf', 2)
        await waitFor(() => expect(delayed).toHaveBeenCalledTimes(1))
        expect(remove).toBeEnabled()
        expect(host.kept(SESSION).attachments).toHaveLength(1)
        if (by === 'pointer') await person.pointer({ target: remove, keys: '[MouseLeft>]' })
        else {
          remove.focus()
          await person.keyboard('[Space>]')
        }
      } finally {
        await act(async () => {
          finish()
          await wait
        })
      }
      const both = 'Remove one.pdf and the other files kept with this draft'
      await waitFor(() => expect(screen.getByRole('button', { name: both })).toBeEnabled())
      expect(screen.getByRole('button', { name: both })).toBe(remove)
      const ids = host.binds.map((item) => item.transfer_id)
      expect(new Set(ids).size).toBe(2)
      const confirmed = JSON.stringify(host.kept(SESSION))
      expect(host.kept(SESSION)).toMatchObject({ draftId: before.draftId, revision: '3' })
      if (by === 'pointer') await person.pointer({ target: remove, keys: '[/MouseLeft]' })
      else {
        expect(remove).toHaveFocus()
        await person.keyboard('[/Space]')
      }
      expect(end, 'a held press cannot clear the newly bound file').not.toHaveBeenCalled()
      expect(read).not.toHaveBeenCalled()
      expect(host.ended).toEqual([])
      expect(JSON.stringify(host.kept(SESSION))).toBe(confirmed)
      expect(screen.getAllByText('Added to this draft')).toHaveLength(2)
      await person.click(remove)
      await waitFor(() => expect(host.ended).toEqual([SESSION]))
      expect(end).toHaveBeenCalledTimes(1)
      expect(end.mock.calls[0]?.[2]).toEqual({
        opening: controls.standings.tokenOf(SESSION),
        expected: { draftId: before.draftId, revision: '3', transferIds: ids }
      })
    }, 15000)
  }

  function card() {
    const remove = vi.fn()
    const add = vi.fn()
    const person = userEvent.setup()
    let account = 1
    let opening = 'first'
    const view = (change = 'none') => {
      const clear = change === 'clear'
      const hide = change === 'hide'
      const row = {
        key: 'one', sessionId: SESSION, name: 'one.pdf', byteLen: 12, handle: null, note: null, awaited: false,
        phase: hide ? { kind: 'kept', words: null } as const : { kind: 'bound' } as const
      }
      const removal = {
        target: JSON.stringify([change === 'draft' ? 'replacement' : 'original', change === 'revision' ? 4 : 3,
          change === 'order' ? ['two', 'one'] : ['one', 'two']]),
        owner: () => JSON.stringify([account, opening])
      }
      return (
        <UploadRowView removal={removal} row={row} attachment={null} actions={{ remove, add, cancel: vi.fn() }}
          target={44} recovering={clear} unconfirmed={clear} others={1} />
      )
    }
    const mounted = render(view())
    const button = () => screen.getByRole('button', { name: /^(Remove |Hide this file|Clear draft files)/ })
    const change = (next: string) => {
      if (next === 'account') account += 1
      else if (next === 'opening') opening = 'second'
      else mounted.rerender(view(next))
    }
    return { remove, add, person, button, change }
  }

  for (const change of ['order', 'revision', 'draft', 'opening', 'account', 'clear', 'hide'] as const) {
    it('rejects a pointer release after a change of ' + change, async () => {
      const row = card()
      const button = row.button()
      await row.person.pointer({ target: button, keys: '[MouseLeft>]' })
      row.change(change)
      expect(row.button()).toBe(button)
      await row.person.pointer({ target: button, keys: '[/MouseLeft]' })
      expect(row.remove).not.toHaveBeenCalled()
      expect(row.add).not.toHaveBeenCalled()
      fireEvent.click(button, { detail: 0 })
      expect(row.remove).toHaveBeenCalledTimes(1)
    })
  }

  for (const action of ['none', 'clear', 'hide'] as const) {
    it('does not revive a held key when the same row returns for ' + action, async () => {
      const row = card()
      row.change(action)
      const button = row.button()
      button.focus()
      await row.person.keyboard('[Space>]')
      row.change('order')
      row.change(action)
      expect(row.button()).toHaveFocus()
      await row.person.keyboard('[/Space]')
      expect(row.remove).not.toHaveBeenCalled()
      await row.person.keyboard('{Enter}')
      expect(row.remove).toHaveBeenCalledTimes(1)
      await row.person.click(button)
      expect(row.remove).toHaveBeenCalledTimes(2)
      expect(row.add).not.toHaveBeenCalled()
    })
  }

  it('ignores a cancelled pointer click and keeps a later assistive activation', () => {
    const row = card()
    const button = row.button()
    fireEvent.pointerDown(button, { pointerId: 7, button: 0 })
    fireEvent.pointerCancel(button, { pointerId: 7 })
    fireEvent.click(button, { detail: 1 })
    expect(row.remove).not.toHaveBeenCalled()
    fireEvent.click(button, { detail: 0 })
    expect(row.remove).toHaveBeenCalledTimes(1)
  })
})
