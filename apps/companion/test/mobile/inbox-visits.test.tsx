import { act, cleanup, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort } from '../../src/host/port'
import { MobileApp } from '../../src/mobile/MobileApp'

afterEach(cleanup)

const failure = 'This computer is not paired with that host.'
type Destination = 'Chat' | 'terminal'

// Hold the choice before the host switches. Both the card and the page can change meanwhile.
async function start() {
  const { port, controls } = fakeHost()
  const studio = {
    name: 'studio', reference: 'studio-reference', in_use: true, mark: '3fa9-1c07-b2e4-77ab',
    authority: 'view sessions', owner: false, grant_expires_at_ms: null, in_contact: true
  }
  const laptop = { name: 'laptop', reference: 'laptop-reference', inbox_epoch: 3 }
  controls.setPairing({ hosts: [studio, { ...studio, ...laptop, in_use: false, mark: '77bc-db3b-2424-b1f2' }] })
  controls.setHostInUse({ kind: 'paired', name: studio.name, reference: studio.reference })
  controls.setOtherHosts([{ ...laptop, contact: { state: 'in_contact' } }])
  const turn = controls.records.attentionItem('attention.review_ready')
  const sessionId = turn.session_id
  if (sessionId === null) throw new Error('Missing scripted session')
  const inbox = controls.records.attentionRead({
    session_id: null, include_acknowledged: false, max_items: '200', after: null
  })
  const publish = (serial: number) => {
    const item = serial === 7 ? { ...turn, revision: '1', summary: 'Three files changed on the laptop' } : turn
    controls.setInboxHosts([{
      ...laptop, read_serial: serial, read_at_ms: Date.now(), result: { ...inbox, items: [item] },
      sessions: [{ session_id: sessionId, display_number: '1' }], session_list_empty: false
    }])
  }
  publish(7)

  const choices: string[] = []
  const replies: string[] = []
  let release: (success: boolean) => void = () => undefined
  const gate = new Promise<boolean>((resolve) => { release = resolve })
  // The connection can update before the command returns. Count the refresh after that update.
  let reads = 0
  let finish: () => void = () => undefined
  const reply = new Promise<void>((resolve) => { finish = resolve })
  const delayed: HostPort = {
    ...port,
    inboxHosts: () => {
      reads += 1
      return port.inboxHosts()
    },
    hostsUse: async (reference) => {
      choices.push(reference)
      const success = await gate
      replies.push(reference)
      if (!success) throw new Error(failure)
      const selected = await port.hostsUse(reference)
      await reply
      return selected
    }
  }
  render(
    <AppProvider port={delayed}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  await screen.findByText('Three files changed on the laptop')
  const person = userEvent.setup()
  const card = () => {
    const rows = screen.getAllByTestId('needs-you-finished-card').filter((row) => row.dataset.host === laptop.name)
    expect(rows).toHaveLength(1)
    return rows[0]
  }
  const choose = async (destination: Destination) => {
    const source = within(card())
    await person.click(destination === 'Chat'
      ? source.getByRole('link', { name: /Session 1 · laptop/ })
      : source.getByRole('button', { name: /^Open terminal/ }))
  }
  const answer = async (success: boolean) => {
    expect(replies).toHaveLength(0)
    await act(async () => {
      release(success)
      await gate
    })
    expect(replies, 'one reply for the pending visit').toEqual([laptop.reference])
    expect(controls.usedHosts).toEqual(success ? [laptop.reference] : [])
    if (success) {
      const before = reads
      await act(async () => {
        finish()
        await reply
      })
      expect(reads, 'one host list refresh after the choice returns').toBe(before + 1)
    }
  }
  const refresh = async () => {
    publish(8)
    act(() => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => expect(card().querySelector('.nu-title')?.textContent).toBe(turn.summary))
  }
  return { person, controls, sessionId, choices, choose, answer, refresh }
}

describe('a delayed visit from Needs you', () => {
  for (const destination of ['Chat', 'terminal'] as const) {
    for (const away of ['Computers', 'Settings'] as const) {
      for (const result of ['success', 'failure'] as const) {
        it(`leaves ${away} in place on late ${destination} ${result}`, async () => {
          const { person, controls, choose, choices, answer } = await start()
          await choose(destination)
          expect(choices).toEqual(['laptop-reference'])
          expect(controls.standings.opens).toHaveLength(0)
          const opener = screen.getByRole('button', { name: away })
          await person.click(opener)
          const focus = away === 'Settings'
            ? within(await screen.findByRole('dialog', { name: 'Settings' })).getByRole('button', { name: 'Close settings' })
            : opener
          await waitFor(() => expect(focus).toHaveFocus())
          await answer(result === 'success')

          expect(document.querySelectorAll('.m-session').length, 'late choice must not navigate').toBe(0)
          expect(document.body.textContent, 'late choice must not report a stale error').not.toContain(failure)
          expect(document.querySelector('.toast-text')).toBeNull()
          expect(controls.standings.opens).toHaveLength(0)
          expect(controls.terminalViews).toHaveLength(0)
          expect(focus).toHaveFocus()
          if (away === 'Settings') {
            await person.click(focus)
            await waitFor(() => expect(opener).toHaveFocus())
            expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Needs you')
          } else {
            expect(opener).toHaveAttribute('aria-current', 'page')
            expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Computers')
          }
          expect(document.querySelector('.m-session, .toast-text')).toBeNull()
          expect(controls.submissions).toBe(0)
        })
      }
    }

    it(`keeps only the first ${destination} visit when a refreshed card offers the other action`, async () => {
      const { person, controls, sessionId, choices, choose, answer, refresh } = await start()
      await choose(destination)
      await refresh()
      await choose(destination === 'Chat' ? 'terminal' : 'Chat')
      expect(choices, 'one choice across both card actions').toEqual(['laptop-reference'])
      expect(controls.standings.opens).toHaveLength(0)
      await answer(true)
      await waitFor(() => expect(controls.standings.opens.map((s) => s.sessionId)).toEqual([sessionId]))
      expect(document.querySelectorAll('.m-session')).toHaveLength(1)
      expect(document.querySelector('.m-session')).toHaveAttribute('data-pane', destination === 'Chat' ? 'semantic' : 'terminal')
      await person.click(screen.getByRole('button', { name: /^Back to Needs you/ }))
      const filters = within(screen.getByRole('group', { name: 'Filter the inbox' }))
      expect(filters.getByRole('button', { name: /^Needs you/ })).toHaveFocus()
      expect(document.querySelector('.m-session, .toast-text')).toBeNull()
      expect(controls.standings.opens.map((s) => s.sessionId)).toEqual([sessionId])
      expect(controls.submissions).toBe(0)
    })
  }
})
