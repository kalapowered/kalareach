/**
 * The phone's session reads the output the host retained for it.
 *
 * The phone's session screen has the retained output over its views, reached from the terminal's tray
 * or from the button beside a sentence: it opens at the live end, reads older pages as the reader goes
 * up, and a change of view and back returns the reader to the place they left. The output is read by the same view the desktop uses,
 * with the same method and the same bounds.
 */

import type { ReactNode } from 'react'
import { describe, expect, it, vi } from 'vitest'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AGENT_READ_CADENCE_MS } from '../../src/app/agent'
import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { HostPort, SessionStanding } from '../../src/host/port'
import { MobileSession } from '../../src/mobile/views/MobileSession'
import { useLifecycle } from '../../src/mobile/useLifecycle'
import { OUTPUT_PAGE_BYTES, OUTPUT_WINDOW_BYTES } from '../../src/model/output'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SHARE = '5d0e2a40-77aa-4b2c-9d3e-000000000901'

/** What the host says of an opening under a share that lets the session's output be seen. */
const OPEN_UNDER_SHARE: SessionStanding = {
  state: 'open',
  via: 'share',
  grant_id: SHARE,
  actions: ['session.view'],
  includes_live_screen: true,
  history_from_ms: null,
  ends_at_ms: null
}

/** The session view on its own, as the phone's shell renders it, under `grantId` when it names one. */
function OnSession({ grantId = null, sessionId = SESSION_MAIN }: {
  readonly grantId?: string | null
  readonly sessionId?: string
}): ReactNode {
  const lifecycle = useLifecycle(null)
  return (
    <MobileSession
      sessionId={sessionId}
      grantId={grantId}
      surface="ios"
      lifecycle={lifecycle}
      connected={true}
      onBack={() => undefined}
    />
  )
}

function screenOn(port: HostPort, grantId: string | null = null): ReactNode {
  return (
    <AppProvider port={port}>
      <OnSession grantId={grantId} />
    </AppProvider>
  )
}

/** Opens the retained output as a person does where the live screen stands: from the terminal, by the tray's item. */
async function openOutput(person: ReturnType<typeof userEvent.setup>): Promise<void> {
  await person.click(await screen.findByRole('tab', { name: 'Terminal' }))
  await person.click(await screen.findByRole('button', { name: 'More keys and options' }))
  await person.click(await screen.findByTestId('tray-output'))
}

/** The pages the output holds, by the cursor each begins at. */
const held = () =>
  [...document.querySelectorAll<HTMLElement>('[data-from]')].map((page) => page.dataset.from ?? '')

/** The scroller, placed at `top`, as a reader scrolling puts it. */
function scrollTo(top: number, height = 1000): void {
  const element = screen.getByTestId('output-scroll')
  Object.defineProperty(element, 'scrollHeight', { configurable: true, value: height })
  Object.defineProperty(element, 'clientHeight', { configurable: true, value: 200 })
  element.scrollTop = top
  fireEvent.scroll(element)
}

describe("the phone's session reads the session's retained output (KR-REQ-13.15)", () => {
  it('has an output over the terminal, reached from its tray and open at the live end', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <OnSession />
      </AppProvider>
    )
    await screen.findByRole('tab', { name: 'Chat' })
    expect(screen.getAllByRole('tab').map((tab) => tab.textContent)).toEqual(['Chat', 'Terminal'])

    await openOutput(person)
    expect(await screen.findByTestId('retained-output')).toBeInTheDocument()
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('finished 900 tests')
    })
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
  })

  it('returns the reader to the page they were reading after a change of view and back', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    // More than a page of output, so that going back reads an older page.
    controls.records.appendOutput(
      SESSION_MAIN,
      Array.from({ length: 6000 }, (_, line) => `output line ${String(line).padStart(5, '0')}`).join('\r\n')
    )
    render(
      <AppProvider port={port}>
        <OnSession />
      </AppProvider>
    )
    await openOutput(person)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })

    // Reading back, so that an older page is read and the reader is no longer at the live end.
    act(() => {
      scrollTo(10)
    })
    await waitFor(() => {
      expect(held().length).toBeGreaterThan(1)
    })
    const reading = held()
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'false')

    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    expect(screen.queryByTestId('retained-output')).toBeNull()
    await openOutput(person)

    // The window is the one the reader left, not a new one opened at the live end.
    expect(held()).toEqual(reading)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'false')
  })
})

describe("the phone's output is the grant the screen opened the session under (KR-REQ-13.15)", () => {
  it('asks for every page under the screen’s opening, and reads nothing before the host says it is open', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.standings.answerOpens(SESSION_MAIN, {
      state: 'reconnecting',
      reason: 'Contact with the session was lost.',
      capacity: false
    })
    render(screenOn(port, SHARE))
    // The screen opens on the conversation. The person shows the terminal, which cannot be shown while the opening is
    // not open: the way into the output stands beside the sentence.
    await person.click(await screen.findByRole('tab', { name: 'Terminal' }))
    await person.click(await screen.findByRole('button', { name: 'Open the output' }))
    expect(await screen.findByText('Not in contact with this host')).toBeInTheDocument()
    expect(controls.standings.carried.filter((call) => call.command === 'historyPage')).toEqual([])

    act(() => {
      controls.standings.say(SESSION_MAIN, OPEN_UNDER_SHARE)
    })
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('finished 900 tests')
    })
    const token = controls.standings.tokenOf(SESSION_MAIN)
    expect(token).toBeDefined()
    const pages = controls.standings.carried.filter((call) => call.command === 'historyPage')
    expect(pages.length).toBeGreaterThan(0)
    expect(pages.every((call) => call.opening === token)).toBe(true)
  })

  it('shows nothing read under the pairing once the session is opened under a share', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const view = render(screenOn(port))
    await openOutput(person)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })

    // The share's first read is held, so what the view shows meanwhile is what it kept.
    const reads = controls.hold('historyPage')
    controls.standings.answerOpens(SESSION_MAIN, OPEN_UNDER_SHARE)
    view.rerender(screenOn(port, SHARE))
    await waitFor(() => {
      expect(reads.count).toBeGreaterThan(0)
    })
    expect(held()).toEqual([])
    expect(screen.getByTestId('output-scroll').textContent).not.toContain('finished 900 tests')

    reads.release()
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('finished 900 tests')
    })
  })

  it('reads under the new opening while a read made under the old one is still on its way', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const view = render(screenOn(port))
    await openOutput(person)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })

    // The next read at the live end, made under the pairing, is on its way when the grant changes.
    const reads = controls.hold('historyPage')
    await waitFor(
      () => {
        expect(reads.count).toBe(1)
      },
      { timeout: 5000 }
    )
    controls.standings.answerOpens(SESSION_MAIN, OPEN_UNDER_SHARE)
    view.rerender(screenOn(port, SHARE))

    // The share's own first read is made without waiting for the old one to end, and what the old
    // one answers is not shown.
    await waitFor(() => {
      expect(reads.count).toBeGreaterThan(1)
    })
    reads.release()
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('finished 900 tests')
    })
    expect(held()).toHaveLength(1)
  })

  it('shows nothing a screen that has gone read under the pairing, when the session is opened again under a share', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const first = render(screenOn(port))
    await openOutput(person)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })

    // The pairing's next read at the live end carries output only the pairing is shown, and is on
    // its way when the person goes back and opens the session again, under a share.
    controls.records.appendOutput(SESSION_MAIN, 'seen only under the pairing\r\n')
    const reads = controls.hold('historyPage')
    await waitFor(
      () => {
        expect(reads.count).toBe(1)
      },
      { timeout: 5000 }
    )
    // The screen goes and a new one opens the same session under the share, in the same window.
    first.rerender(<AppProvider port={port}>{null}</AppProvider>)
    controls.standings.answerOpens(SESSION_MAIN, OPEN_UNDER_SHARE)
    first.rerender(screenOn(port, SHARE))
    await openOutput(person)
    await waitFor(() => {
      expect(reads.count).toBeGreaterThan(1)
    })

    // The gone screen's read answers while the share's first read is still held.
    await act(async () => {
      reads.answer(0)
      await new Promise((resolve) => {
        setTimeout(resolve, 0)
      })
    })
    expect(held()).toEqual([])
    expect(screen.getByTestId('output-scroll').textContent).not.toContain('seen only under the pairing')

    reads.release()
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('finished 900 tests')
    })
  })
})

const erase = '\r\u001b[K'
const clock = ['10:00:00', '10:00:30', '10:01:00', '10:01:30']
const reset = '\r\r\u001b[0m\u001b[27m\u001b[24m\u001b[J'

describe('phone output versions', () => {
  it('leaves a Zsh clock unread in Chat and counts only retained redraws around a command on return', async () => {
    const { port, controls } = fakeHost()
    const id = controls.addShellSession()
    const ends: number[] = []
    const host: HostPort = {
      ...port,
      historyPage: async (params, opening) => {
        if (ends.length >= 20) throw new Error('Unexpected history read beyond the fixture')
        const answer = await port.historyPage(params, opening)
        ends.push(Number(answer.next_cursor))
        return answer
      }
    }
    const advance = async (ms: number) => {
      await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
    }
    const show = async () => {
      fireEvent.click(screen.getByRole('tab', { name: 'Terminal' }))
      await advance(0)
      fireEvent.click(screen.getByRole('button', { name: 'More keys and options' }))
      fireEvent.click(screen.getByTestId('tray-output'))
      await advance(0)
    }
    const old = 'previous output\r\n'
    controls.records.appendOutput(id, old)
    vi.useFakeTimers()
    const view = render(<AppProvider port={host}><OnSession sessionId={id} /></AppProvider>)
    try {
      await advance(0)
      await show()
      expect(held()).toEqual(['0'])
      fireEvent.click(screen.getByRole('tab', { name: 'Chat' }))
      expect(screen.queryByTestId('retained-output')).toBeNull()
      const reads = ends.length

      // One ASCII frame every 30 seconds. The command at midnight also occupies one 64-byte slot.
      const prompts = Array.from({ length: 11 * 1024 }, (_, tick) =>
        'user@studio ~/work/kalareach % ' + new Date(tick * 30_000).toISOString().slice(11, 19) + ' > ')
      const frames = prompts.map((prompt) => reset + prompt + '\u001b[K')
      const split = 2 * 24 * 120
      frames.splice(split, 0, 'cat build.log\u001b[?2004l\r\r\nbuild completed successfully\r\n00:00:00\r\n')
      expect(frames.every((frame) => frame.length === 64)).toBe(true)
      controls.records.appendOutput(id, frames.join(''))
      await advance(30_000)
      expect(screen.getByRole('tab', { name: 'Chat' })).toHaveAttribute('aria-selected', 'true')
      expect(ends).toHaveLength(reads)

      await show()
      const output = screen.getByTestId('output-scroll').querySelector('.output-text')
      if (!output) throw new Error('Missing retained output')
      const result = 'cat build.log\nbuild completed successfully\n00:00:00\n\n'
      const starts = new Set<number>()
      const end = Number(controls.records.outputEnd(id))
      // The host can answer short at its memory boundary. Check each full window independently.
      for (let read = 0; read < 14; read++) {
        expect(ends.length - reads).toBe(read + 1)
        const through = ends[ends.length - 1]
        const added = through - ends[ends.length - 2]
        expect(added).toBeGreaterThan(0)
        expect(added).toBeLessThanOrEqual(OUTPUT_PAGE_BYTES)
        if (through - old.length >= OUTPUT_WINDOW_BYTES) {
          const pages = held().map(Number)
          const from = pages[0]
          expect(pages).toEqual(ends.slice(-pages.length - 1, -1))
          expect(through - from).toBeLessThanOrEqual(OUTPUT_WINDOW_BYTES)
          expect(through - from).toBeGreaterThan(OUTPUT_WINDOW_BYTES - OUTPUT_PAGE_BYTES)
          const first = (from - old.length) / 64
          const last = (through - old.length) / 64 - 2 // The command takes one slot.
          starts.add(first)
          // One page span and one text span per page, plus two disclosure buttons and their fragments.
          expect(output.querySelectorAll('*').length).toBeLessThanOrEqual(2 * pages.length + 8)
          const buttons = Array.from(output.querySelectorAll('button'), (button) => button.getAttribute('aria-label'))
          expect(buttons).toEqual([
            'Show ' + (split - first - 1) + ' earlier versions',
            'Show ' + (last - split) + ' earlier versions'
          ])
          const shown = Array.from(output.querySelectorAll('[data-after]'), (part) => part.textContent).join('')
          expect(shown.length).toBe(2 * prompts[0].length + result.length)
          expect(shown).toBe(prompts[split - 1] + result + prompts[last])
          if (through === end) {
            expect(starts.size).toBeGreaterThanOrEqual(4)
            fireEvent.click(screen.getByRole('button', { name: 'All versions' }))
            const all = prompts.slice(first, split).join('\n') + result + prompts.slice(split).join('\n')
            expect(output.textContent === all, 'every retained prompt and command in order').toBe(true)
            return
          }
        }
        await advance(AGENT_READ_CADENCE_MS)
      }
      throw new Error('The reader did not reach the end in 14 reads')
    } finally {
      view.unmount()
      vi.useRealTimers()
    }
  })

  it('does not carry an unfinished disclosure to another session with the same return offsets', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const first = controls.addShellSession()
    const second = controls.addShellSession()
    expect(first).not.toBe(second)
    const later = clock.map((time) => time.replace(/^10/, '11'))
    controls.records.appendOutput(first, clock.join(erase))
    controls.records.appendOutput(second, later.join(erase))
    const end = controls.records.outputEnd(first)
    expect(controls.records.outputEnd(second)).toBe(end)
    const session = (id: string) => <AppProvider port={port}><OnSession sessionId={id} /></AppProvider>
    const view = render(session(first))
    await openOutput(person)
    await person.click(await screen.findByRole('button', { name: 'Show 3 earlier versions' }))
    expect(screen.getByRole('button', { name: 'Hide 3 earlier versions' })).toHaveAttribute('aria-expanded', 'true')
    const key = () => document.querySelector('[data-version]')?.getAttribute('data-version')
    const original = key()
    expect(original).toBeTruthy()
    controls.records.appendOutput(first, '\r\u001b[')
    act(() => { document.dispatchEvent(new Event('visibilitychange')) })
    await waitFor(() => { expect(held().at(-1)).toBe(String(end)) }, { timeout: 5000 })
    const text = () => screen.getByTestId('output-scroll').querySelector('.output-text')?.textContent
    expect(text()).toBe(clock.join('\n'))

    view.rerender(session(second))
    expect(await screen.findByRole('button', { name: 'Show 3 earlier versions' })).toHaveAttribute('aria-expanded', 'false')
    expect(key()).toBe(original)
    expect(text()).toContain(later[3])
    expect(text()).not.toContain(later[0])
    await person.click(screen.getByRole('button', { name: 'All versions' }))
    expect(text()).toBe(later.join('\n'))
  })

  it('drops a revealed Zsh frame when a new grant starts within the next reset', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const records = controls.records
    records.appendOutput(SESSION_MAIN, reset + 'private\u001b[K\r')
    const boundary = records.outputEnd(SESSION_MAIN)
    records.appendOutput(SESSION_MAIN, reset.slice(1) + 'fragment\u001b[K' +
      clock.map((time) => reset + time + '\u001b[K').join(''))
    const view = render(screenOn(port))
    await openOutput(person)
    await person.click(await screen.findByRole('button', { name: 'Show 5 earlier versions' }))
    expect(screen.getByTestId('output-scroll').textContent).toContain('private\nfragment\n' + clock.join('\n'))
    records.reachOutputFrom(SESSION_MAIN, boundary)
    controls.standings.answerOpens(SESSION_MAIN, OPEN_UNDER_SHARE)
    view.rerender(screenOn(port, SHARE))
    const show = await screen.findByRole('button', { name: 'Show 3 earlier versions' })
    expect(show).toHaveAttribute('aria-expanded', 'false')
    const output = screen.getByTestId('output-scroll').querySelector('.output-text')
    expect(output?.textContent).not.toContain('private')
    expect(output?.textContent).toContain('fragment')
    await person.click(screen.getByRole('button', { name: 'All versions' }))
    expect(output?.textContent).toBe('\nfragment\n' + clock.join('\n'))
  })

  it('keeps the choice and disclosures for this opening and updates an expanded line', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.records.appendOutput(SESSION_MAIN, '\r\n' + clock.join(erase))
    render(screenOn(port))
    await openOutput(person)
    const reveal = await screen.findByRole('button', { name: 'Show 3 earlier versions' })
    const scroll = screen.getByTestId('output-scroll')
    expect(scroll.textContent).not.toContain(clock[0])
    expect(scroll.textContent).toContain(clock[3])
    reveal.focus()
    await person.keyboard('{Enter}')
    expect(reveal).toHaveFocus()
    expect(reveal).toHaveAttribute('aria-expanded', 'true')
    expect(scroll.textContent).toContain(clock.join('\n'))
    controls.records.appendOutput(SESSION_MAIN, erase + '10:02:00')
    await waitFor(() => { expect(reveal).toHaveTextContent('Hide 4 earlier versions') }, { timeout: 5000 })
    expect(reveal).toHaveFocus()
    expect(scroll.textContent).toContain(clock.join('\n') + '\n10:02:00')
    await person.click(screen.getByRole('button', { name: 'All versions' }))
    expect(scroll.querySelector('button')).toBeNull()
    await person.click(screen.getByRole('tab', { name: 'Chat' }))
    await openOutput(person)
    expect(screen.getByRole('button', { name: 'All versions' })).toHaveAttribute('aria-pressed', 'true')
    await person.click(screen.getByRole('button', { name: 'Compact' }))
    expect(screen.getByRole('button', { name: 'Hide 4 earlier versions' })).toHaveAttribute('aria-expanded', 'true')
  })

  it('resets both the choice and the expanded group under a different grant', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.records.appendOutput(SESSION_MAIN, '\n' + clock.join(erase))
    const view = render(screenOn(port))
    await openOutput(person)
    await person.click(await screen.findByRole('button', { name: 'Show 3 earlier versions' }))
    await person.click(screen.getByRole('button', { name: 'All versions' }))
    const reads = controls.hold('historyPage')
    controls.standings.answerOpens(SESSION_MAIN, OPEN_UNDER_SHARE)
    view.rerender(screenOn(port, SHARE))
    await waitFor(() => { expect(reads.count).toBeGreaterThan(0) })
    expect(screen.getByTestId('output-scroll').textContent).not.toContain(clock[3])
    reads.release()
    expect(await screen.findByRole('button', { name: 'Show 3 earlier versions' })).toHaveAttribute('aria-expanded', 'false')
    expect(screen.getByRole('button', { name: 'Compact' })).toHaveAttribute('aria-pressed', 'true')
  })

  it('keeps the first fragment at the grant boundary visible beside two erased versions', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    const records = controls.records
    records.appendOutput(SESSION_MAIN, 'private prefix ')
    records.reachOutputFrom(SESSION_MAIN, records.outputEnd(SESSION_MAIN))
    const first = ['fragment', 'second', 'third']
    records.appendOutput(SESSION_MAIN, first.join(erase) + '\n' + clock.join(erase))
    render(screenOn(port))
    await openOutput(person)
    await screen.findByRole('button', { name: 'Show 3 earlier versions' })
    const scroll = screen.getByTestId('output-scroll')
    expect(scroll.textContent).toContain(first.join('\n'))
    expect(scroll.textContent).not.toContain('private prefix')
    await person.click(screen.getByRole('button', { name: 'All versions' }))
    expect(scroll.querySelector('.output-text')?.textContent).toBe([...first, ...clock].join('\n'))
  })

  it('shows every version and the reason above the disclosure limit', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.records.appendOutput(SESSION_MAIN, '\n' + (['a', 'b', 'c'].join(erase) + '\n').repeat(2049))
    render(screenOn(port))
    await openOutput(person)
    await screen.findByText('Too many updates for Compact. All versions appear below.')
    expect(screen.getByRole('button', { name: 'Compact' })).toBeDisabled()
    expect(screen.getByRole('button', { name: 'All versions' })).toHaveAttribute('aria-pressed', 'true')
    expect(screen.getByTestId('output-scroll').textContent).toContain('a\nb\nc\n'.repeat(2049))
    expect(document.querySelectorAll('.output-reveal')).toHaveLength(0)
  })
})
