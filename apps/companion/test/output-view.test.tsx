/**
 * A session's retained output, read with `history.page`'s cursor and byte bound.
 *
 * The view opens at the live end, reads older pages as the reader scrolls up and newer ones as they
 * scroll back down, holds a bounded window, decodes the bytes into the text the session printed,
 * keeps up with new output only at the live end, and says what the host no longer keeps.
 */

import { useEffect } from 'react'
import { afterEach, describe, expect, it } from 'vitest'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import type { HistoryPageParams, HistoryPageResult } from '@kalareach/protocol'

import { App } from '../src/App'
import { AppProvider, useApp } from '../src/app/state'
import { fakeHost } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import type { Openings } from '../src/model/openings'
import { PAST_THE_END } from '../src/model/output'
import { RetainedOutput } from '../src/views/Output'

const SESSION_MAIN = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const SESSION_BUILD = '8a7b6c50-22bb-4c3d-8e4f-000000000102'

/** The scripted host, with every page read it is asked for recorded. */
function recording(): { port: HostPort; asked: HistoryPageParams[]; controls: ReturnType<typeof fakeHost>['controls'] } {
  const { port, controls } = fakeHost()
  const asked: HistoryPageParams[] = []
  return {
    controls,
    asked,
    port: {
      ...port,
      historyPage: (params) => {
        asked.push(params)
        return port.historyPage(params)
      }
    }
  }
}

function openOutput(port: HostPort, pageBytes = 4096, windowBytes = 12_288, sessionId = SESSION_MAIN): void {
  render(
    <AppProvider port={port}>
      <RetainedOutput sessionId={sessionId} pageBytes={pageBytes} windowBytes={windowBytes} />
    </AppProvider>
  )
}

/** The pages the view holds, by the cursor each begins at. */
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

describe('the retained output (KR-REQ-13.15)', () => {
  it('opens at the live end, with a cursor and a byte bound, and shows the text it printed', async () => {
    const { port, asked } = recording()
    openOutput(port)

    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    // First where the output ends now, then the page before that end, bounded.
    expect(asked[0]).toEqual({ session_id: SESSION_MAIN, from_cursor: PAST_THE_END, max_bytes: '1' })
    const end = BigInt(asked[1]?.from_cursor ?? '0') + BigInt(asked[1]?.max_bytes ?? '0')
    expect(BigInt(asked[1]?.max_bytes ?? '0')).toBe(4096n)
    const text = screen.getByTestId('output-scroll').textContent ?? ''
    expect(text).toContain('finished 900 tests')
    // Colours and the title are what a terminal acts on, not what the session printed.
    expect(text).not.toContain('\u001b')
    expect(text).not.toContain('kalareach — zsh')
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
    expect(end).toBeGreaterThan(0n)
  })

  it('reads older pages as the reader scrolls up, and newer ones as they come back down', async () => {
    const { port, asked } = recording()
    openOutput(port)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    const [last] = held()

    act(() => {
      scrollTo(10)
    })
    await waitFor(() => {
      expect(held()).toHaveLength(2)
    })
    // The page before the first, ending exactly where it begins.
    const older = asked.at(-1)
    expect(BigInt(older?.from_cursor ?? '0') + BigInt(older?.max_bytes ?? '0')).toBe(BigInt(last ?? '0'))

    // A third page fits the window; a fourth does not, and the newest page goes.
    act(() => {
      scrollTo(10)
    })
    await waitFor(() => {
      expect(held()).toHaveLength(3)
    })
    act(() => {
      scrollTo(10)
    })
    await waitFor(() => {
      expect(held()).not.toContain(last)
    })
    expect(held()).toHaveLength(3)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'false')

    // Back down: the page after the last is read again.
    act(() => {
      scrollTo(900)
    })
    await waitFor(() => {
      expect(held()).toContain(last)
    })
  })

  it('says what the host no longer keeps, and why, once the reader reaches it', async () => {
    const { port } = recording()
    // Pages as large as the host allows reach its oldest output in one step back.
    openOutput(port, 65_536, 524_288)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    act(() => {
      scrollTo(10)
    })
    expect(await screen.findByTestId('output-gap')).toHaveTextContent(
      'Output before this is not kept: it was older than the host keeps output for.'
    )
  })

  it('keeps up with new output at the live end, and leaves a reader who scrolled away', async () => {
    const { port, controls } = recording()
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_MAIN} pageBytes={65_536} cadenceMs={20} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    controls.records.appendOutput(SESSION_MAIN, '\r\n$ echo written after\r\nwritten after\r\n')
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('written after')
    })

    // Scrolled away, the reader is left where they are while more is written.
    act(() => {
      scrollTo(300)
    })
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'false')
    controls.records.appendOutput(SESSION_MAIN, 'later still\r\n')
    await act(async () => {
      await new Promise((resolve) => {
        setTimeout(resolve, 120)
      })
    })
    expect(screen.getByTestId('output-scroll').textContent).not.toContain('later still')

    // Back at the live end, it keeps up again.
    act(() => {
      scrollTo(800)
    })
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('later still')
    })
  })

  it('reads on from where an answer the host cut short ended, until the page it asked for is whole', async () => {
    const { port, asked, controls } = recording()
    // Pages that do not line up with where the host's memory begins, so reading back crosses it.
    openOutput(port, 3000, 9000)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    for (const count of [2, 3]) {
      act(() => {
        scrollTo(10)
      })
      await waitFor(() => {
        expect(held()).toHaveLength(count)
      })
    }
    const end = controls.records.outputEnd(SESSION_MAIN)
    // Three whole pages back from the end, each where the one after it begins.
    expect(held()).toEqual([String(end - 9000n), String(end - 6000n), String(end - 3000n)])
    // The last of them was read in two answers: the host stopped at its memory's edge.
    const cut = asked.filter((each) => BigInt(each.from_cursor) === end - 8192n)
    expect(cut).toHaveLength(1)
    expect(screen.getByTestId('output-scroll').textContent).not.toContain('\u001b')
  })

  it('starts again where the host’s output now begins when it let go of what came after the window, and says so', async () => {
    const { port, controls } = recording()
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_MAIN} pageBytes={65_536} cadenceMs={20} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    // More output than the host keeps arrives before the next read: what came straight after the
    // window has gone too.
    const before = controls.records.outputEnd(SESSION_MAIN)
    controls.records.appendOutput(SESSION_MAIN, `${'x'.repeat(200)}\r\nafter the gap\r\n`)
    controls.records.forgetOutput(SESSION_MAIN, before + 100n)
    await waitFor(() => {
      expect(held()).toEqual([String(before + 100n)])
    })
    expect(screen.getByTestId('output-scroll').textContent).toContain('after the gap')
    expect(screen.getByTestId('output-gap')).toHaveTextContent(
      'Output before this is not kept: it was older than the host keeps output for.'
    )
    // And it keeps up from there.
    controls.records.appendOutput(SESSION_MAIN, 'and after that\r\n')
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('and after that')
    })
  })

  it('keeps only what it asked for when the host answers from later than asked and reads past it', async () => {
    const { port, controls } = recording()
    openOutput(port, 3000, 9000)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    // The host lets output go up to partway through the page before the window's first, so it
    // answers the next read back from there, as many bytes as were asked for: past the window.
    const end = controls.records.outputEnd(SESSION_MAIN)
    controls.records.forgetOutput(SESSION_MAIN, end - 4000n)
    act(() => {
      scrollTo(10)
    })
    await waitFor(() => {
      expect(held()).toEqual([String(end - 4000n), String(end - 3000n)])
    })
    expect(screen.getByTestId('output-gap')).toHaveTextContent(
      'Output before this is not kept: it was older than the host keeps output for.'
    )
  })

  it('reads on at the live end when the host let go of everything after a reader who had scrolled back', async () => {
    const { port, controls } = recording()
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_MAIN} pageBytes={3000} windowBytes={6000} cadenceMs={20} />
      </AppProvider>
    )
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    // Back two pages: the newest page leaves the window, so the reader is no longer at the end.
    for (const count of [2, 3]) {
      act(() => {
        scrollTo(10)
      })
      await waitFor(() => {
        expect(held().length).toBeGreaterThanOrEqual(Math.min(count, 2))
      })
    }
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'false')
    })
    // Everything the host kept goes, and then the reader comes back down.
    controls.records.forgetOutput(SESSION_MAIN, controls.records.outputEnd(SESSION_MAIN))
    act(() => {
      scrollTo(900)
    })
    await waitFor(() => {
      expect(held()).toEqual([])
    })
    // With the pages gone the browser puts the scroller back at the top, which is a scroll.
    act(() => {
      scrollTo(0, 200)
    })
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
    controls.records.appendOutput(SESSION_MAIN, 'written once it had all gone\r\n')
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('written once it had all gone')
    })
  })

  it('keeps reading at the live end of a session that had written nothing, and shows what it writes', async () => {
    const { port, controls } = fakeHost()
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_BUILD} cadenceMs={20} />
      </AppProvider>
    )
    expect(await screen.findByTestId('output-empty')).toBeInTheDocument()
    controls.records.appendOutput(SESSION_BUILD, '$ echo first\r\nfirst\r\n')
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('first')
    })
    expect(screen.queryByTestId('output-empty')).toBeNull()
  })

  it('says the host keeps nothing when a session wrote nothing it kept', async () => {
    const { port } = fakeHost()
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_BUILD} />
      </AppProvider>
    )
    expect(await screen.findByTestId('output-empty')).toHaveTextContent(
      'The host keeps nothing this session wrote.'
    )
  })

  it('says why the host would not give the output, and reads again when asked', async () => {
    const person = userEvent.setup()
    const { port, controls } = fakeHost()
    controls.setConnected(false)
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_MAIN} />
      </AppProvider>
    )
    expect(await screen.findByText("This session's output could not be read")).toBeInTheDocument()
    act(() => {
      controls.setConnected(true)
    })
    await person.click(screen.getByRole('button', { name: 'Try again' }))
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    expect(screen.queryByText("This session's output could not be read")).toBeNull()
  })

  it('begins where a paired device’s grant reaches, and says the output before it is not available to the device', async () => {
    const { port, asked, controls } = recording()
    controls.reachAsPairedDevice()
    const end = controls.records.outputEnd(SESSION_MAIN)
    const reach = end - 5000n
    controls.records.reachOutputFrom(SESSION_MAIN, reach)
    openOutput(port, 3000, 9000)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    // The first read back is asked from before the reach and answered from it, with the reach as
    // the oldest output: the window starts there, and no output before it is shown.
    act(() => {
      scrollTo(10)
    })
    await waitFor(() => {
      expect(held()).toEqual([String(reach), String(end - 3000n)])
    })
    expect(screen.getByTestId('output-gap')).toHaveTextContent('Output before this is not available to this device.')
    expect(screen.getByTestId('output-gap')).not.toHaveTextContent('not kept')
    // The reach ends the read: scrolling to the top again asks the host nothing more. The view
    // decides that before it asks, in the scroll's own turn, so nothing is waited for.
    const reads = asked.length
    act(() => {
      scrollTo(10)
    })
    expect(asked).toHaveLength(reads)
  })

  it('says what a paired device is shown of a session that has written nothing it may see, and shows what comes after', async () => {
    const { port, controls } = fakeHost()
    controls.reachAsPairedDevice()
    controls.records.reachOutputFrom(SESSION_MAIN, controls.records.outputEnd(SESSION_MAIN))
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_MAIN} cadenceMs={20} />
      </AppProvider>
    )
    expect(await screen.findByTestId('output-empty')).toHaveTextContent(
      'This session has written nothing this device may see yet.'
    )
    controls.records.appendOutput(SESSION_MAIN, '$ echo after\r\nwritten after the grant\r\n')
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('written after the grant')
    })
    expect(screen.queryByTestId('output-empty')).toBeNull()
    expect(screen.getByTestId('output-scroll').textContent).not.toContain('finished 900 tests')
  })

  it('is one of the session views, beside the conversation and the terminal', async () => {
    const person = userEvent.setup()
    const { port } = fakeHost()
    render(
      <AppProvider
        port={port}
        initialPlace={{ view: 'session', sessionId: SESSION_MAIN, pane: 'semantic' }}
      >
        <App />
      </AppProvider>
    )
    await person.click(await screen.findByRole('tab', { name: 'Output' }))
    expect(await screen.findByTestId('retained-output')).toBeInTheDocument()
    await waitFor(() => {
      expect(screen.getByTestId('output-scroll').textContent).toContain('finished 900 tests')
    })
  })

  it('lays the pages out as one run of text, so the edge of a page breaks no line', async () => {
    const { port, controls } = scripted()
    // No line feed anywhere: three pages of one line.
    controls.records.appendOutput(SESSION_BUILD, 'x'.repeat(10_000))
    openOutput(port, 4096, 12_288, SESSION_BUILD)
    await waitFor(() => {
      expect(held()).toHaveLength(1)
    })
    for (const count of [2, 3]) {
      act(() => {
        scrollTo(10)
      })
      await waitFor(() => {
        expect(held()).toHaveLength(count)
      })
    }
    const scroller = screen.getByTestId('output-scroll')
    const run = scroller.querySelectorAll('pre')
    expect(run).toHaveLength(1)
    for (const each of scroller.querySelectorAll('[data-from]')) {
      expect(each.tagName).toBe('SPAN')
      expect(each.parentElement).toBe(run[0])
    }
    expect(scroller.textContent).toBe('x'.repeat(10_000))
  })
})

/** What a session wrote when it repainted one line: a return and an erase, with no text between. */
const REPAINT = '\r\u001b[K'

/** `count` repaints, which are four bytes each and read as no text and one line end. */
const repaints = (count: number) => REPAINT.repeat(count)

let unlay: (() => void) | null = null

afterEach(() => {
  unlay?.()
  unlay = null
})

/**
 * Gives the scroller a layout, as a browser would: a view `view` pixels high and `row` pixels for
 * each line of its text. jsdom lays nothing out, so a scroller has no height unless a case gives it
 * one; the reads that fill a view start only where the view has a height.
 */
function laidOut(view = 200, row = 20): void {
  const scroller = (element: Element) => element.getAttribute('data-testid') === 'output-scroll'
  Object.defineProperty(HTMLElement.prototype, 'clientHeight', {
    configurable: true,
    get(this: HTMLElement): number {
      return scroller(this) ? view : 0
    }
  })
  Object.defineProperty(HTMLElement.prototype, 'scrollHeight', {
    configurable: true,
    get(this: HTMLElement): number {
      return scroller(this) ? (this.textContent ?? '').split('\n').length * row + 24 : 0
    }
  })
  unlay = () => {
    Reflect.deleteProperty(HTMLElement.prototype, 'clientHeight')
    Reflect.deleteProperty(HTMLElement.prototype, 'scrollHeight')
  }
}

/** The scripted host, with each read it is asked for recorded, and a way to answer one differently. */
function scripted(
  answer: (
    call: number,
    params: HistoryPageParams,
    real: () => Promise<HistoryPageResult>,
    controls: ReturnType<typeof fakeHost>['controls']
  ) => Promise<HistoryPageResult> = (_call, _params, real) => real()
): { port: HostPort; asked: HistoryPageParams[]; controls: ReturnType<typeof fakeHost>['controls'] } {
  const { port, controls } = fakeHost()
  const asked: HistoryPageParams[] = []
  return {
    controls,
    asked,
    port: {
      ...port,
      historyPage: (params) => {
        asked.push(params)
        return answer(asked.length, params, () => port.historyPage(params), controls)
      }
    }
  }
}

/** A host that holds the read that is `call`th asked for until `release` is called. */
function holding(call: number): ReturnType<typeof scripted> & { release: () => void } {
  let release: () => void = () => undefined
  const host = scripted((index, _params, real) => {
    if (index !== call) return real()
    return new Promise<HistoryPageResult>((resolve, reject) => {
      release = () => {
        void real().then(resolve, reject)
      }
    })
  })
  return {
    ...host,
    release: () => {
      release()
    }
  }
}

/** Opens the build session's output with the live end's own reads far off, so that only the view's reads are counted. */
function openFilling(port: HostPort, windowBytes = 40_960, pageBytes = 4096) {
  return render(
    <AppProvider port={port}>
      <RetainedOutput sessionId={SESSION_BUILD} pageBytes={pageBytes} windowBytes={windowBytes} cadenceMs={600_000} />
    </AppProvider>
  )
}

/** Lets what is on its way finish, and shows that nothing more is asked. */
const pause = (ms = 150) =>
  act(async () => {
    await new Promise((resolve) => {
      setTimeout(resolve, ms)
    })
  })

/** The output that a session wrote when it repainted one line over and over: 20,503 bytes, five pages and a bit. */
const REPAINTED = `first line\r\n${repaints(5120)}last line\r\n`

let captured: Openings | undefined

/** Takes the store of openings out of the app, for a case that replaces one. */
function Capture(): null {
  const { openings } = useApp()
  useEffect(() => {
    captured = openings
  }, [openings])
  return null
}

describe('the view reading older pages by itself while its text does not fill it (KR-REQ-13.15)', () => {
  it('reads each older page in turn to the start of the output, and shows the text it printed', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(
      () => {
        expect(held()[0]).toBe('0')
      },
      { timeout: 4000 }
    )
    await pause()
    expect(held()).toEqual(['0', '23', '4119', '8215', '12311', '16407'])
    // The probe, the page at the end, and one read for each page older than that.
    expect(asked).toHaveLength(7)
    expect(screen.getByTestId('output-scroll').textContent).toBe('first line\n\nlast line\n')
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
  })

  it('stops when the text fills the view', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    const rows = Array.from({ length: 10 }, (_, index) => `row ${String(index).padStart(2, '0')}\r\n`).join('')
    controls.records.appendOutput(SESSION_BUILD, `${repaints(1024)}${rows}${repaints(3072)}end\r\n`)
    openFilling(port)
    await waitFor(
      () => {
        expect(held()[0]).toBe('85')
      },
      { timeout: 4000 }
    )
    await pause()
    // The probe, the page at the end and three older pages; the page before those is not read.
    expect(held()).toEqual(['85', '4181', '8277', '12373'])
    expect(asked).toHaveLength(5)
    expect(screen.getByTestId('output-scroll').textContent).toContain('row 09')
  })

  it('stops where the host says it no longer keeps output', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    controls.records.forgetOutput(SESSION_BUILD, 6000n)
    openFilling(port)
    expect(await screen.findByTestId('output-gap', {}, { timeout: 4000 })).toHaveTextContent(
      'Output before this is not kept: it was older than the host keeps output for.'
    )
    await pause()
    expect(held()).toEqual(['6000', '8215', '12311', '16407'])
    // The probe, the page at the end, two pages, and the read that was answered from where the host's output begins.
    expect(asked).toHaveLength(5)
  })

  it('stops where the grant of a paired device begins', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    controls.reachAsPairedDevice()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    controls.records.reachOutputFrom(SESSION_BUILD, 8215n)
    openFilling(port)
    expect(await screen.findByTestId('output-gap', {}, { timeout: 4000 })).toHaveTextContent(
      'Output before this is not available to this device.'
    )
    await pause()
    expect(held()).toEqual(['8215', '12311', '16407'])
    expect(asked).toHaveLength(5)
  })

  it('stops when an answer is empty, with no start in sight', async () => {
    laidOut()
    const { port, asked, controls } = scripted(async (call, params, real) => {
      const result = await real()
      if (call !== 3) return result
      const upTo = String(BigInt(params.from_cursor) + BigInt(params.max_bytes))
      return { ...result, from_cursor: upTo, next_cursor: upTo, bytes: '' }
    })
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    await pause()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(3)
  })

  it('stops when the first cursor does not move back', async () => {
    laidOut()
    const { port, asked, controls } = scripted(async (call, params, real) => {
      const result = await real()
      if (call !== 3) return result
      // An answer from where the window already begins, with bytes that are not older than it.
      const upTo = BigInt(params.from_cursor) + BigInt(params.max_bytes)
      return { ...result, from_cursor: String(upTo), next_cursor: String(upTo + 4096n) }
    })
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    await pause()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(3)
  })

  it('stops when an answer does not join the window', async () => {
    laidOut()
    const { port, asked, controls } = scripted(async (call, params, real) => {
      const result = await real()
      // The first older read is answered as far as 100 bytes in; the read on from there is answered from elsewhere.
      if (call === 3) return { ...result, next_cursor: String(BigInt(params.from_cursor) + 100n) }
      if (call === 4) return { ...result, from_cursor: String(BigInt(params.from_cursor) + 7n) }
      return result
    })
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(4)
    })
    await pause()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(4)
  })

  it('stops after eight requests of its own, however short the text stays', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    // Fourteen pages of repaints and a line: more than eight reads reach.
    controls.records.appendOutput(SESSION_BUILD, `${repaints(14 * 1024)}x\r\n`)
    openFilling(port, 81_920)
    await waitFor(
      () => {
        expect(held()).toHaveLength(9)
      },
      { timeout: 6000 }
    )
    await pause()
    expect(held()).toHaveLength(9)
    // The probe and the page at the end, then eight reads.
    expect(asked).toHaveLength(10)
    expect(screen.queryByTestId('output-gap')).toBeNull()
  })

  it('stops after 512 KiB fetched, counting what was fetched and not what the window still holds', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    // Ten pages of 64 KiB and a line.
    controls.records.appendOutput(SESSION_BUILD, `${repaints(160 * 1024)}x\r\n`)
    openFilling(port, 1_048_576, 65_536)
    await waitFor(
      () => {
        expect(held()).toHaveLength(9)
      },
      { timeout: 15_000 }
    )
    await pause(300)
    expect(held()).toHaveLength(9)
    // The probe, the page at the end in two answers where the host's memory begins, then eight reads of 64 KiB.
    expect(asked).toHaveLength(11)
  }, 30_000)

  it('never lets a page go from the live end to make room for an older one', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port, 12_288)
    await waitFor(
      () => {
        expect(held()).toHaveLength(3)
      },
      { timeout: 4000 }
    )
    await pause()
    // The window holds three pages, so a fourth is not read: the page at the end stays, and stays followed.
    expect(held()).toEqual(['8215', '12311', '16407'])
    expect(asked).toHaveLength(4)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
  })

  it('reads one page at a time', async () => {
    laidOut()
    const { port, asked, controls, release } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    // The read that is out is the only one, however long it takes.
    await pause()
    expect(asked).toHaveLength(3)
    act(() => {
      release()
    })
    await waitFor(
      () => {
        expect(held()[0]).toBe('0')
      },
      { timeout: 4000 }
    )
    expect(asked).toHaveLength(7)
  })

  it('stops when the person scrolls', async () => {
    laidOut()
    const { port, asked, controls, release } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    act(() => {
      fireEvent.scroll(screen.getByTestId('output-scroll'))
    })
    act(() => {
      release()
    })
    await waitFor(() => {
      expect(held()).toEqual(['12311', '16407'])
    })
    await pause()
    // The read that was out ended, and the text is still short, and nothing more is asked.
    expect(held()).toEqual(['12311', '16407'])
    expect(asked).toHaveLength(3)
  })

  it('stops when the view closes', async () => {
    laidOut()
    const { port, asked, controls, release } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    const view = openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    view.unmount()
    act(() => {
      release()
    })
    await pause()
    expect(asked).toHaveLength(3)
  })

  it('stops when the opening changes', async () => {
    laidOut()
    const { port, asked, controls, release } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    const view = (token: string) => (
      <AppProvider port={port}>
        <Capture />
        <RetainedOutput
          sessionId={SESSION_BUILD}
          pageBytes={4096}
          windowBytes={40_960}
          cadenceMs={600_000}
          gate={{ token, running: true }}
        />
      </AppProvider>
    )
    const { rerender } = render(view('one'))
    act(() => {
      captured?.begin(SESSION_BUILD, 'one', null, 0)
    })
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    act(() => {
      captured?.begin(SESSION_BUILD, 'two', null, 0)
    })
    rerender(view('two'))
    act(() => {
      release()
    })
    await pause()
    // One read of an older page was made, under the first opening; the second has made none.
    expect(asked.filter((each) => BigInt(each.from_cursor) < 16_407n)).toHaveLength(1)
  })

  it('stops when a request fails, and says so', async () => {
    laidOut()
    const { port, asked, controls } = scripted((call, _params, real, host) => {
      if (call === 3) host.setConnected(false)
      return real()
    })
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    expect(await screen.findByText("This session's output could not be read", {}, { timeout: 4000 })).toBeInTheDocument()
    await pause()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(3)
  })
})
