/**
 * A session's retained output, read with `history.page`'s cursor and byte bound.
 *
 * The view opens at the live end, reads older pages as the reader scrolls up and newer ones as they
 * scroll back down, holds a bounded window, decodes the bytes into the text the session printed,
 * keeps up with new output only at the live end, and says what the host no longer keeps.
 */

import { useEffect } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import type { HistoryPageParams, HistoryPageResult } from '@kalareach/protocol'
import { base64UrlToBytes, bytesToBase64Url } from '@kalareach/protocol'

import { App } from '../src/App'
import { AppProvider, useApp } from '../src/app/state'
import { fakeHost } from '../src/host/fake'
import type { HostPort } from '../src/host/port'
import type { Openings } from '../src/model/openings'
import { PAST_THE_END } from '../src/model/output'
import { matchVersions, outputVersions } from '../src/views/OutputVersions'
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

/** What a session wrote when it repainted one line: a return and an erase, with nothing printed between. */
const REPAINT = '\r\u001b[K'

/**
 * `count` repaints: four bytes each, and no text. A run of them leaves one pending return, which the
 * next printed character or line feed makes one line end.
 */
const repaints = (count: number) => REPAINT.repeat(count)

let unlay: (() => void) | null = null

afterEach(() => {
  unlay?.()
  unlay = null
  vi.unstubAllGlobals()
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

/**
 * The scripted host, with each read it is asked for recorded, with the opening each was made under,
 * and a way to answer one differently.
 */
function scripted(
  answer: (
    call: number,
    params: HistoryPageParams,
    real: () => Promise<HistoryPageResult>,
    controls: ReturnType<typeof fakeHost>['controls']
  ) => Promise<HistoryPageResult> = (_call, _params, real) => real()
): {
  port: HostPort
  asked: HistoryPageParams[]
  openings: (string | undefined)[]
  controls: ReturnType<typeof fakeHost>['controls']
} {
  const { port, controls } = fakeHost()
  const asked: HistoryPageParams[] = []
  const openings: (string | undefined)[] = []
  return {
    controls,
    asked,
    openings,
    port: {
      ...port,
      historyPage: (params, opening) => {
        asked.push(params)
        openings.push(opening)
        return answer(asked.length, params, () => port.historyPage(params, opening), controls)
      }
    }
  }
}

/** An answer cut after its first `count` bytes, as a host answers where its memory or a segment ends. */
function cut(result: HistoryPageResult, count: number): HistoryPageResult {
  const kept = base64UrlToBytes(result.bytes).subarray(0, count)
  return {
    ...result,
    next_cursor: String(BigInt(result.from_cursor) + BigInt(kept.length)),
    bytes: bytesToBase64Url(kept)
  }
}

/**
 * A host that holds the read that is `call`th asked for until `release` is called, and then answers
 * it short, with its first `count` bytes, when `count` is given.
 */
function holding(
  call: number,
  count?: number
): ReturnType<typeof scripted> & { release: () => void; answered: () => Promise<void> } {
  let release: () => Promise<void> = () => Promise.resolve()
  // Ends when the held answer has been handed to the view: the signal that a stop case waits for.
  let answered: Promise<void> = Promise.resolve()
  const host = scripted((index, _params, real) => {
    if (index !== call) return real()
    return new Promise<HistoryPageResult>((resolve, reject) => {
      release = () =>
        real().then((result) => {
          resolve(count === undefined ? result : cut(result, count))
        }, reject)
    })
  })
  return {
    ...host,
    release: () => {
      answered = release()
    },
    answered: () => answered
  }
}

/**
 * Opens the build session's output with the live end's own reads far off, so that only the view's
 * reads are counted. A read at the live end is made by `readLiveEnd`.
 */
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

/** One turn of the event loop: whatever answers are ready have been taken and acted on. */
const turn = () => pause(0)

/** How many reads asked for output older than the page at the live end, which is where the fill reads. */
const olderReads = (asked: readonly HistoryPageParams[]): number => {
  const end = BigInt(asked[1]?.from_cursor ?? '0')
  return asked.filter((each) => BigInt(each.from_cursor) < end).length
}

/**
 * A person scrolls the pane to `top` while its text is far over the view: 1 is near the top, and 800
 * is the foot. The text is as it was after, so that only the event is the person's.
 */
function personScrolls(top: number): void {
  const element = screen.getByTestId('output-scroll')
  Object.defineProperty(element, 'scrollHeight', { configurable: true, value: 1000 })
  element.scrollTop = top
  fireEvent.scroll(element)
  Reflect.deleteProperty(element, 'scrollHeight')
}

/**
 * Has the session write one more line and the view read it at the live end. The read runs after the
 * one that was out, so the page it adds shows that the read that was out has ended; the layout that
 * follows would start a read of older output if the fill were not over. The count that comes back is
 * the reads of older output so far.
 */
async function readLiveEnd(controls: ReturnType<typeof fakeHost>['controls'], asked: readonly HistoryPageParams[]) {
  const end = String(controls.records.outputEnd(SESSION_BUILD))
  controls.records.appendOutput(SESSION_BUILD, 'live line\r\n')
  act(() => {
    document.dispatchEvent(new Event('visibilitychange'))
  })
  await waitFor(() => {
    expect(held().at(-1)).toBe(end)
  })
  return olderReads(asked)
}

/**
 * The output of a session that wrote a return and an erase, with nothing printed between, 5,120
 * times between a first line and a last: 20,503 bytes, five pages and a bit.
 */
const REPAINTED = `first line\r\n${repaints(5120)}last line\r\n`

/** The callbacks of the size observers that a case has made, to call when it says a size changed. */
const resized: (() => void)[] = []

/** A size observer that tells its callback only when a case says the size changed. */
class FakeResizeObserver {
  constructor(callback: () => void) {
    resized.push(callback)
  }

  observe(): void {
    return undefined
  }

  unobserve(): void {
    return undefined
  }

  disconnect(): void {
    return undefined
  }
}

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
    await turn()
    expect(held()).toEqual(['0', '23', '4119', '8215', '12311', '16407'])
    // The probe, the page at the end, and one read for each page older than that.
    expect(asked).toHaveLength(7)
    expect(screen.getByTestId('output-scroll').textContent).toBe('first line\n\nlast line\n')
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
    // The start is met: a read at the live end adds a page, and no older read follows it.
    expect(await readLiveEnd(controls, asked)).toBe(5)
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
    await turn()
    // The probe, the page at the end and three older pages; the page before those is not read.
    expect(held()).toEqual(['85', '4181', '8277', '12373'])
    expect(asked).toHaveLength(5)
    expect(screen.getByTestId('output-scroll').textContent).toContain('row 09')
    // The text fills the view: a read at the live end adds a page, and no older read follows it.
    expect(await readLiveEnd(controls, asked)).toBe(3)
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
    await turn()
    expect(held()).toEqual(['6000', '8215', '12311', '16407'])
    // The probe, the page at the end, two pages, and the read that was answered from where the host's output begins.
    expect(asked).toHaveLength(5)
    expect(await readLiveEnd(controls, asked)).toBe(3)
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
    await turn()
    expect(held()).toEqual(['8215', '12311', '16407'])
    expect(asked).toHaveLength(5)
    expect(await readLiveEnd(controls, asked)).toBe(3)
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
    await turn()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(3)
    // After the stop a read at the live end adds a page, and no read of older output follows it.
    expect(await readLiveEnd(controls, asked)).toBe(1)
    expect(held()).toEqual(['16407', '20503'])
  })

  it('stops at once when the first answer is empty, whatever its cursors say', async () => {
    laidOut()
    const { port, asked, controls } = scripted(async (call, params, real) => {
      const result = await real()
      // Nothing, and a cursor that has not moved: asking again from the same place has no ground.
      if (call !== 3) return result
      return { ...result, from_cursor: params.from_cursor, next_cursor: params.from_cursor, bytes: '' }
    })
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    await turn()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(3)
    expect(await readLiveEnd(controls, asked)).toBe(1)
  })

  it('stops when an answer begins where the window already begins', async () => {
    laidOut()
    const { port, asked, controls } = scripted(async (call, params, real) => {
      const result = await real()
      if (call !== 3) return result
      // An answer from where the window already begins, with bytes that are not older than it: the
      // read keeps nothing of it, so what is left is an answer with nothing in it.
      const upTo = BigInt(params.from_cursor) + BigInt(params.max_bytes)
      return { ...result, from_cursor: String(upTo), next_cursor: String(upTo + 4096n) }
    })
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    await turn()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(3)
    expect(await readLiveEnd(controls, asked)).toBe(1)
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
    await turn()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(4)
    expect(await readLiveEnd(controls, asked)).toBe(2)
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
    await turn()
    expect(held()).toHaveLength(9)
    // The probe and the page at the end, then eight reads.
    expect(asked).toHaveLength(10)
    expect(screen.queryByTestId('output-gap')).toBeNull()
    // The text is still short and the start is not met: the pane shows what it has, and a read at the
    // live end adds a page with no older read after it.
    expect(await readLiveEnd(controls, asked)).toBe(8)
  })

  it('keeps the eight phone reads across mode changes during a fill and a return from another pane', async () => {
    laidOut()
    const { port, asked, controls, release } = holding(5)
    controls.records.appendOutput(SESSION_BUILD, (REPAINT + 'printed line').repeat(14 * 256))
    const phone = outputVersions('build')
    const pane = (
      <RetainedOutput sessionId={SESSION_BUILD} phone={phone} pageBytes={4096} windowBytes={81920} cadenceMs={600000} />
    )
    const view = render(<AppProvider port={port}>{pane}</AppProvider>)
    await waitFor(() => { expect(asked).toHaveLength(5) })
    const before = held()
    fireEvent.click(screen.getByRole('button', { name: 'All versions' }))
    fireEvent.click(screen.getByRole('button', { name: 'Compact' }))
    expect(held()).toEqual(before)
    expect(asked).toHaveLength(5)
    release()
    await waitFor(() => { expect(held()).toHaveLength(9) }, { timeout: 6000 })
    await turn()
    expect(olderReads(asked)).toBe(8)
    view.rerender(<AppProvider port={port}>{null}</AppProvider>)
    view.rerender(<AppProvider port={port}>{pane}</AppProvider>)
    await turn()
    expect(olderReads(asked)).toBe(8)
    expect(held()).toHaveLength(9)
  })

  it('keeps a revealed clock when wake splits the next line erase between reads', async () => {
    const { port, controls } = scripted()
    const records = controls.records
    const phone = outputVersions('build')
    const times = ['10:00:01', '10:00:02', '10:00:03']
    const prompts = times.map((time) => 'work % ' + time)
    const printed = ['work % cat build.log', ...times, 'build complete'].join('\r\n') + '\r\n'
    records.appendOutput(SESSION_BUILD, printed + prompts.join(REPAINT))
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_BUILD} phone={phone} cadenceMs={600_000} />
      </AppProvider>
    )
    const show = await screen.findByRole('button', { name: 'Show 2 earlier versions' })
    const output = screen.getByTestId('output-scroll').querySelector('.output-text')
    const shown = () => Array.from(output?.querySelectorAll('[data-after]') ?? [], (node) => node.textContent).join('')
    const prefix = printed.replaceAll('\r\n', '\n')
    expect(shown()).toBe(prefix + prompts[2])
    fireEvent.click(show)
    expect(shown()).toBe(prefix + prompts.join('\n'))
    const wake = async (part: string) => {
      const cursor = String(records.outputEnd(SESSION_BUILD))
      const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden')
      try {
        act(() => { document.dispatchEvent(new Event('visibilitychange')) })
        records.appendOutput(SESSION_BUILD, part)
        visibility.mockReturnValue('visible')
        act(() => { document.dispatchEvent(new Event('visibilitychange')) })
        await waitFor(() => { expect(held().at(-1)).toBe(cursor) })
      } finally {
        visibility.mockRestore()
      }
    }

    // An unfinished escape leaves every version visible, with no disclosure until it completes.
    await wake('\r\u001b[')
    expect(output?.textContent).toBe(prefix + prompts.join('\n'))
    const next = 'work % 10:00:04'
    await wake('K' + next)
    const disclosure = screen.getByRole('button', { name: /3 earlier versions/ })
    expect(disclosure.getAttribute('aria-expanded'), 'the clock stays revealed across a split erase').toBe('true')
    const revealed = prefix + [...prompts, next].join('\n')
    expect(shown()).toBe(revealed)

    // A title change and real command output separate the next group from the one the reader opened.
    await wake('\r\n\u001b]0;finished\u0007' + printed + ['1s', '2s', '3s'].join(REPAINT))
    expect(screen.getByRole('button', { name: 'Show 2 earlier versions' })).toHaveAttribute('aria-expanded', 'false')
    expect(shown()).toBe(revealed + '\n' + prefix + '3s')
    fireEvent.click(screen.getByRole('button', { name: 'All versions' }))
    expect(output?.textContent).toBe(revealed + '\n' + prefix + '1s\n2s\n3s')
  })

  it.each(['newline', 'page eviction'])('forgets the unfinished clock at %s before another group arrives', async (end) => {
    const { port, controls } = scripted()
    const phone = outputVersions('build')
    const clock = ['10:00:00', '10:00:01', '10:00:02'].join(REPAINT)
    const first = ['1s', '2s', '3s', '4s'].join(REPAINT) + '\n' + clock
    const partial = '\r\u001b['
    const drop = end === 'page eviction'
    // The last byte of the erase alone pushes the first page out of the smaller window.
    const bound = drop ? first.length + partial.length : 2 * first.length
    controls.records.appendOutput(SESSION_BUILD, first)
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_BUILD} phone={phone} pageBytes={first.length} windowBytes={bound} cadenceMs={600_000} />
      </AppProvider>
    )
    const append = async (text: string) => {
      const from = String(controls.records.outputEnd(SESSION_BUILD))
      controls.records.appendOutput(SESSION_BUILD, text)
      act(() => { document.dispatchEvent(new Event('visibilitychange')) })
      await waitFor(() => { expect(held().at(-1)).toBe(from) })
    }
    fireEvent.click(await screen.findByRole('button', { name: 'Show 3 earlier versions' }))
    fireEvent.click(screen.getByRole('button', { name: 'Show 2 earlier versions' }))
    const both = phone.read().expanded
    expect(both).toHaveLength(2)
    await append(partial)
    expect(phone.read().expanded).toEqual(both)
    expect(screen.getByRole('button', { name: 'Hide 3 earlier versions' })).toHaveAttribute('aria-expanded', 'true')
    expect(screen.queryByRole('button', { name: /2 earlier versions/ })).toBeNull()

    await append(drop ? 'K' : 'K\n')
    expect(held()[0]).toBe(drop ? String(first.length) : '0')
    const kept = drop ? [] : [both[0]]
    expect(phone.read().expanded).toEqual(kept)
    await append(clock)
    expect(phone.read().expanded).toEqual(kept)
    expect(screen.getByRole('button', { name: 'Show 2 earlier versions' })).toHaveAttribute('aria-expanded', 'false')
    expect(screen.queryAllByRole('button', { name: 'Hide 3 earlier versions' })).toHaveLength(drop ? 0 : 1)
  })

  it('keeps an expanded line as older and newer pages replace both of its ends', async () => {
    laidOut(600)
    const { port, controls } = scripted()
    const printed = Array.from({ length: 24 }, (_, i) => String(i).padStart(4, '0'))
    controls.records.appendOutput(SESSION_BUILD, REPAINT + printed.join(REPAINT))
    const phone = outputVersions('build')
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_BUILD} phone={phone} pageBytes={32} windowBytes={64} cadenceMs={600000} />
      </AppProvider>
    )
    const show = await screen.findByRole('button', { name: 'Show 7 earlier versions' })
    await turn()
    fireEvent.click(show)
    const text = () => screen.getByTestId('output-scroll').querySelector('.output-text')?.textContent
    for (const first of [12, 8, 4]) {
      await turn()
      fireEvent.click(screen.getByRole('button', { name: 'Older' }))
      await waitFor(() => { expect(text()).toContain(printed.slice(first, first + 8).join('\n')) })
      expect(screen.getByRole('button', { name: 'Hide 7 earlier versions' })).toHaveAttribute('aria-expanded', 'true')
      expect(text()).not.toContain(printed[first + 8])
      expect(held()).toHaveLength(2)
    }
    fireEvent.click(screen.getByRole('button', { name: 'All versions' }))
    for (const first of [8, 12, 16]) {
      await turn()
      fireEvent.click(screen.getByRole('button', { name: 'Newer' }))
      await waitFor(() => { expect(text()).toBe(printed.slice(first, first + 8).join('\n')) })
      expect(held()).toHaveLength(2)
    }
    fireEvent.click(screen.getByRole('button', { name: 'Compact' }))
    expect(screen.getByRole('button', { name: 'Hide 7 earlier versions' })).toHaveAttribute('aria-expanded', 'true')
    expect(text()).toContain(printed.slice(16).join('\n'))
  })

  it('never transfers a disclosure between adjacent return ranges, even beyond safe integer precision', () => {
    const first = 9007199254740993n
    const range = (offset: bigint) => ({
      key: String(first + offset), lastKey: String(first + offset + 20n), start: 0, last: 4, end: 5, count: 3
    })
    const selected = { all: false, expanded: [range(0n)] }
    expect(matchVersions(selected, [range(-21n), range(21n)]).expanded).toEqual([])
    const next = matchVersions(selected, [range(-21n), range(20n), range(41n)])
    expect(next.expanded).toEqual([{ key: String(first + 20n), lastKey: String(first + 40n) }])
    expect(matchVersions(next, [range(40n)]).expanded).toHaveLength(1)
    expect(matchVersions(next, [range(41n)]).expanded).toHaveLength(0)
  })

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
    await turn()
    // The window holds three pages, so a fourth is not read: the page at the end stays, and stays followed.
    expect(held()).toEqual(['8215', '12311', '16407'])
    expect(asked).toHaveLength(4)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
    // A read at the live end adds a page, and no older read follows it.
    expect(await readLiveEnd(controls, asked)).toBe(2)
  })

  it('reads one page at a time', async () => {
    laidOut()
    const { port, asked, controls, release } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    // The read that is out is the only one: a read asked for while it is out, the live end's own
    // included, is dropped at once, and it is not made again when the one that is out has ended.
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await turn()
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
      personScrolls(1)
    })
    act(() => {
      release()
    })
    await waitFor(() => {
      expect(held()).toEqual(['12311', '16407'])
    })
    await turn()
    // The read that was out ended, and the text is still short, and nothing more is asked.
    expect(held()).toEqual(['12311', '16407'])
    expect(asked).toHaveLength(3)
    // The person is back at the foot, which is the live end: a read there adds a page, and no older read follows.
    act(() => {
      personScrolls(800)
    })
    expect(await readLiveEnd(controls, asked)).toBe(1)
  })

  it('stops when the person scrolls in the middle of a page that comes in parts', async () => {
    laidOut()
    // The read that is out will be answered with 100 bytes of the page: short of it.
    const { port, asked, controls, release, answered } = holding(3, 100)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    act(() => {
      personScrolls(1)
    })
    act(() => {
      release()
    })
    // The answer has been handed to the view: only then does 'no further request' say anything.
    await act(async () => {
      await answered()
    })
    await turn()
    // The read goes no further: what it had is not shown, and the rest of the page is not asked for.
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(3)
    act(() => {
      personScrolls(800)
    })
    expect(await readLiveEnd(controls, asked)).toBe(1)
  })

  it('stops when the view closes', async () => {
    laidOut()
    const { port, asked, controls, release, answered } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    const view = openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    view.unmount()
    act(() => {
      release()
    })
    // The held answer is handed to the view that is gone; a view that is not there asks for nothing.
    await act(async () => {
      await answered()
    })
    await turn()
    expect(asked).toHaveLength(3)
  })

  it('stops when the view closes in the middle of a page that comes in parts', async () => {
    laidOut()
    const { port, asked, controls, release, answered } = holding(3, 100)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    const view = openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    view.unmount()
    act(() => {
      release()
    })
    await act(async () => {
      await answered()
    })
    await turn()
    // The rest of the page is not asked for by a view that is not there.
    expect(asked).toHaveLength(3)
  })

  /**
   * Opens `token` on the stand-in host, as a screen's own opening does. The host refuses a read that
   * carries an opening it does not hold, so a case that reads under one starts it here first.
   */
  const openedOnHost = (port: HostPort, token: string) =>
    port.openSession({ sessionId: SESSION_BUILD, grantId: null, opening: token })

  /** A view of the build session's output under the opening `token`, which the store knows. */
  const underOpening = (port: HostPort, token: string, running = true) => (
    <AppProvider port={port}>
      <Capture />
      <RetainedOutput
        sessionId={SESSION_BUILD}
        pageBytes={4096}
        windowBytes={40_960}
        cadenceMs={600_000}
        gate={{ token, running }}
      />
    </AppProvider>
  )

  it('stops when the opening changes', async () => {
    laidOut()
    const { port, asked, controls, release, answered } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openedOnHost(port, 'one')
    const { rerender } = render(underOpening(port, 'one'))
    act(() => {
      captured?.begin(SESSION_BUILD, 'one', null, 0)
    })
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    // The screen's store moves to the second opening; the host stays on the first, so that the read
    // that is out still answers and only the view's own stop keeps it from asking again.
    act(() => {
      captured?.begin(SESSION_BUILD, 'two', null, 0)
    })
    rerender(underOpening(port, 'two'))
    act(() => {
      release()
    })
    await act(async () => {
      await answered()
    })
    // The host holds the second opening now, so that the live end can be read under it: the read adds
    // a page, and the one read of an older page, made under the first opening, is still the only one.
    await openedOnHost(port, 'two')
    expect(await readLiveEnd(controls, asked)).toBe(1)
  })

  it('stops when the opening changes in the middle of a page that comes in parts', async () => {
    laidOut()
    const { port, asked, openings, controls, release, answered } = holding(3, 100)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openedOnHost(port, 'one')
    const { rerender } = render(underOpening(port, 'one'))
    act(() => {
      captured?.begin(SESSION_BUILD, 'one', null, 0)
    })
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    // The screen's store moves to the second opening; the host stays on the first, so that the read
    // that is out still answers, and answers short, and only the view's own stop ends the page.
    act(() => {
      captured?.begin(SESSION_BUILD, 'two', null, 0)
    })
    rerender(underOpening(port, 'two'))
    const before = asked.length
    act(() => {
      release()
    })
    await act(async () => {
      await answered()
    })
    await turn()
    // No read was made under the opening that was replaced after its read ended.
    expect(openings.slice(before)).not.toContain('one')
    // The host holds the second opening now, so that the live end can be read under it: the read adds
    // a page, and the one read of older output is the only one.
    await openedOnHost(port, 'two')
    expect(await readLiveEnd(controls, asked)).toBe(1)
  })

  it('asks nothing when the opening stops running while a check that waited for a read is resumed', async () => {
    resized.length = 0
    vi.stubGlobal('ResizeObserver', FakeResizeObserver)
    laidOut()
    const { port, asked, controls, release } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openedOnHost(port, 'one')
    const { rerender } = render(underOpening(port, 'one'))
    act(() => {
      captured?.begin(SESSION_BUILD, 'one', null, 0)
    })
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    // The size changes while the first older read is out: the check that this raises waits for it.
    act(() => {
      for (const each of resized) each()
    })
    // The opening stops running while the read is held, and then the read answers.
    rerender(underOpening(port, 'one', false))
    act(() => {
      release()
    })
    await waitFor(() => {
      expect(held()).toEqual(['12311', '16407'])
    })
    await turn()
    // The check that waited resumed with the render that made it, where the opening still ran: it asks
    // for nothing, as the one that follows the page does not.
    expect(asked).toHaveLength(3)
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
    await turn()
    expect(held()).toEqual(['16407'])
    expect(asked).toHaveLength(3)
    // The host is reachable again: a read at the live end adds a page, and no older read follows.
    controls.setConnected(true)
    expect(await readLiveEnd(controls, asked)).toBe(1)
  })

  it('asks again when the view changes size, once it has a height', async () => {
    resized.length = 0
    vi.stubGlobal('ResizeObserver', FakeResizeObserver)
    // The view has no height when its text first comes, so nothing is read for it.
    laidOut(0)
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(held()).toEqual(['16407'])
    })
    await turn()
    expect(asked).toHaveLength(2)
    // The view is laid out, and its size is seen to change.
    laidOut()
    expect(resized.length).toBeGreaterThan(0)
    act(() => {
      for (const each of resized) each()
    })
    await waitFor(
      () => {
        expect(held()[0]).toBe('0')
      },
      { timeout: 4000 }
    )
    await turn()
    expect(asked).toHaveLength(7)
  })

  it('keeps a phone at the live end on a resize scroll before observation and honours the next reader scroll', async () => {
    resized.length = 0
    vi.stubGlobal('ResizeObserver', FakeResizeObserver)
    laidOut()
    const { port, controls, asked } = scripted()
    controls.records.appendOutput(SESSION_BUILD, 'visible\n'.repeat(40))
    render(
      <AppProvider port={port}>
        <RetainedOutput sessionId={SESSION_BUILD} phone={outputVersions('reflow')} cadenceMs={600000} />
      </AppProvider>
    )
    await waitFor(() => { expect(held()).toHaveLength(1) })
    await turn()
    const element = screen.getByTestId('output-scroll')
    const reads = asked.length
    const before = element.scrollHeight
    // An earlier resize clamped the scroll to zero. Its scroll event arrives after the font grew.
    laidOut(300, 48)
    expect(element.scrollHeight).toBeGreaterThan(before)
    element.scrollTop = 0
    fireEvent.scroll(element)
    expect(element).toHaveAttribute('data-following', 'true')
    expect(element.scrollTop).toBe(element.scrollHeight)
    expect(asked).toHaveLength(reads)
    // At the same layout a scroll really does belong to the reader.
    element.scrollTop = 140
    fireEvent.scroll(element)
    expect(element).toHaveAttribute('data-following', 'false')
    act(() => {
      for (const observer of resized) observer()
    })
    expect(element.scrollTop).toBe(140)
    expect(asked).toHaveLength(reads)
  })

  it('puts the newest rows at the foot again when the pane gets shorter while the window follows', async () => {
    resized.length = 0
    vi.stubGlobal('ResizeObserver', FakeResizeObserver)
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
    await turn()
    expect(asked).toHaveLength(7)
    const element = screen.getByTestId('output-scroll')
    const before = element.scrollHeight
    expect(element.scrollTop).toBe(before)
    // The pane is half as high and each row twice as tall: the text is longer than it was at the foot.
    laidOut(100, 40)
    expect(element.scrollHeight).toBeGreaterThan(before)
    act(() => {
      for (const each of resized) each()
    })
    expect(element.scrollTop).toBe(element.scrollHeight)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
    // The event that the move raised is the view's own: it reads nothing and the window still follows.
    act(() => {
      fireEvent.scroll(element)
    })
    await turn()
    expect(asked).toHaveLength(7)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
  })

  it('does not read again on a change of size once a stop was met', async () => {
    resized.length = 0
    vi.stubGlobal('ResizeObserver', FakeResizeObserver)
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, `${repaints(14 * 1024)}x\r\n`)
    openFilling(port, 81_920)
    await waitFor(
      () => {
        expect(held()).toHaveLength(9)
      },
      { timeout: 6000 }
    )
    await turn()
    expect(asked).toHaveLength(10)
    // The eight requests are spent: the size changing counts them again for nobody.
    expect(resized.length).toBeGreaterThan(0)
    act(() => {
      for (const each of resized) each()
    })
    await turn()
    expect(asked).toHaveLength(10)
    expect(held()).toHaveLength(9)
    // A read at the live end adds a page, and no older read follows it.
    expect(await readLiveEnd(controls, asked)).toBe(8)
  })

  it('reads the page before the first only where the window has room for the bytes up to where the output begins', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    controls.records.forgetOutput(SESSION_BUILD, 14_000n)
    // The window has room for the page at the end and the 2,407 bytes before it, and not for a whole
    // page. The request still asks for a page, 4,096 bytes, and the host answers with what it keeps.
    openFilling(port, 6600)
    expect(await screen.findByTestId('output-gap', {}, { timeout: 4000 })).toHaveTextContent(
      'Output before this is not kept: it was older than the host keeps output for.'
    )
    await turn()
    expect(held()).toEqual(['14000', '16407'])
    expect(asked).toHaveLength(3)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
    // A read at the live end adds a page, and no older read follows.
    expect(await readLiveEnd(controls, asked)).toBe(1)
  })
})

describe('an older page and the live end, at a window that is full (KR-REQ-13.15)', () => {
  /** The pages of a full window of three: the page at the end and the two before it. */
  const FULL = ['8215', '12311', '16407']

  /** Opens the build session's output in a window of three pages, and waits for the fill to end on the room. */
  async function openFull(port: HostPort, asked: readonly HistoryPageParams[]): Promise<void> {
    openFilling(port, 12_288)
    await waitFor(
      () => {
        expect(held()).toHaveLength(3)
      },
      { timeout: 4000 }
    )
    await turn()
    // The probe, the page at the end and the two older pages the room allowed.
    expect(held()).toEqual(FULL)
    expect(asked).toHaveLength(4)
  }

  /** What stands: no older request was made, the newest page is still there, and the pane still follows. */
  function expectLiveEnd(asked: readonly HistoryPageParams[], reads: number): void {
    expect(olderReads(asked)).toBe(2)
    expect(asked).toHaveLength(reads)
    expect(held()).toEqual(FULL)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
  }

  it('asks for no older page on a scroll event that the browser raised after a size change', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openFull(port, asked)
    // The text fits the view and the pane follows it. The browser moved the scroller to the top, as it
    // does where a pane grows and its position is past the new end: an event that neither the view's own
    // writes nor a person made, at the foot of a text that does not overflow.
    act(() => {
      const element = screen.getByTestId('output-scroll')
      element.scrollTop = 0
      fireEvent.scroll(element)
    })
    await turn()
    expectLiveEnd(asked, 4)
  })

  it('asks for no older page on a scroll event that finds the foot of a text a few pixels over the view', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openFull(port, asked)
    act(() => {
      const element = screen.getByTestId('output-scroll')
      // Ten pixels over, scrolled the ten pixels: the foot, with the top of the text under 120 px away.
      Object.defineProperty(element, 'scrollHeight', { configurable: true, value: 210 })
      Object.defineProperty(element, 'clientHeight', { configurable: true, value: 200 })
      element.scrollTop = 10
      fireEvent.scroll(element)
    })
    await turn()
    expectLiveEnd(asked, 4)
  })

  it('goes on filling after a scroll event that finds the foot of a text that fits', async () => {
    laidOut()
    const { port, asked, controls, release } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    act(() => {
      const element = screen.getByTestId('output-scroll')
      element.scrollTop = 0
      fireEvent.scroll(element)
    })
    act(() => {
      release()
    })
    // The event was no reader's: the fill reads on to the start of the output.
    await waitFor(
      () => {
        expect(held()[0]).toBe('0')
      },
      { timeout: 4000 }
    )
    await turn()
    expect(asked).toHaveLength(7)
  })

  it('goes on filling after a scroll event at the foot of a window that follows, over the view by a few pixels', async () => {
    laidOut()
    const { port, asked, controls, release } = holding(3)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    await waitFor(() => {
      expect(asked).toHaveLength(3)
    })
    act(() => {
      const element = screen.getByTestId('output-scroll')
      // Ten pixels over the view and scrolled the ten pixels: the foot of a window that follows. The
      // event is nobody's act, and the text is as it was after it.
      Object.defineProperty(element, 'scrollHeight', { configurable: true, value: 210 })
      element.scrollTop = 10
      fireEvent.scroll(element)
      Reflect.deleteProperty(element, 'scrollHeight')
    })
    act(() => {
      release()
    })
    // The fill was not ended by it: it reads on to the start of the output.
    await waitFor(
      () => {
        expect(held()[0]).toBe('0')
      },
      { timeout: 4000 }
    )
    await turn()
    expect(asked).toHaveLength(7)
  })

  it('asks for no older page when the view changes size, the fill having ended on the room', async () => {
    resized.length = 0
    vi.stubGlobal('ResizeObserver', FakeResizeObserver)
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openFull(port, asked)
    expect(resized.length).toBeGreaterThan(0)
    act(() => {
      for (const each of resized) each()
    })
    await turn()
    expectLiveEnd(asked, 4)
  })

  it('repeats a read at the live end that failed, and not a read of older output', async () => {
    laidOut()
    const { port, asked, controls } = scripted((call, _params, real, host) => {
      if (call === 5) host.setConnected(false)
      return real()
    })
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openFull(port, asked)
    const person = userEvent.setup()
    // The read at the live end fails.
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    expect(await screen.findByText("This session's output could not be read")).toBeInTheDocument()
    expect(asked).toHaveLength(5)
    controls.setConnected(true)
    await person.click(screen.getByRole('button', { name: 'Try again' }))
    await waitFor(() => {
      expect(screen.queryByText("This session's output could not be read")).toBeNull()
    })
    // The sixth read is the live end's again, from where the output ends, and the window is as it was.
    expect(asked[5]?.from_cursor).toBe(String(controls.records.outputEnd(SESSION_BUILD)))
    expectLiveEnd(asked, 6)
  })

  it('repeats a failed read of the fill as the fill, which goes on to the start of the output', async () => {
    laidOut()
    const { port, asked, controls } = scripted((call, _params, real, host) => {
      if (call === 3) host.setConnected(false)
      return real()
    })
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    openFilling(port)
    expect(await screen.findByText("This session's output could not be read", {}, { timeout: 4000 })).toBeInTheDocument()
    await turn()
    expect(held()).toEqual(['16407'])
    controls.setConnected(true)
    await userEvent.setup().click(screen.getByRole('button', { name: 'Try again' }))
    // The read is made again as the fill's own: the fill that it began goes on, and the start is met.
    await waitFor(
      () => {
        expect(held()[0]).toBe('0')
      },
      { timeout: 4000 }
    )
    await turn()
    expect(held()).toEqual(['0', '23', '4119', '8215', '12311', '16407'])
    // The probe, the page at the end, the read that failed and the five older pages.
    expect(asked).toHaveLength(8)
  })

  it('still reads an older page when a person scrolls a text that overflows, at a full window', async () => {
    laidOut()
    const { port, asked, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openFull(port, asked)
    // The person is 50 px down a text that is far over the view: the rule that keeps the live end
    // must not stop them, and the newest page goes to make room for the older one.
    scrollTo(50)
    await waitFor(() => {
      expect(held()).toEqual(['4119', '8215', '12311'])
    })
    expect(asked).toHaveLength(5)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'false')
  })

  it('reads one older page after a live poll when the reader scrolled up while it was out', async () => {
    laidOut()
    const { port, asked, controls, release, answered } = holding(5)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openFull(port, asked)
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(asked[4]?.from_cursor).toBe(String(controls.records.outputEnd(SESSION_BUILD)))
    })
    scrollTo(50)
    scrollTo(20)
    expect(asked).toHaveLength(5)
    expect(held()).toEqual(FULL)
    await act(async () => {
      release()
      await answered()
    })
    await waitFor(() => {
      expect(held()).toEqual(['4119', '8215', '12311'])
    })
    expect(asked).toHaveLength(6)
    expect(asked[5]?.from_cursor).toBe('4119')
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'false')
  })

  it.each([400, 800])('drops the scroll request when the reader returns to %i before the live poll ends', async (top) => {
    laidOut()
    const { port, asked, controls, release, answered } = holding(5)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openFull(port, asked)
    act(() => {
      document.dispatchEvent(new Event('visibilitychange'))
    })
    await waitFor(() => {
      expect(asked[4]?.from_cursor).toBe(String(controls.records.outputEnd(SESSION_BUILD)))
    })
    scrollTo(50)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'false')
    scrollTo(top)
    await act(async () => {
      release()
      await answered()
    })
    await turn()
    expect(asked).toHaveLength(5)
    expect(held()).toEqual(FULL)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', String(top === 800))
  })

  it('keeps the newest page where the person was back at the foot by the time the older page came', async () => {
    laidOut()
    const { port, asked, controls, release, answered } = holding(5)
    controls.records.appendOutput(SESSION_BUILD, REPAINTED)
    await openFull(port, asked)
    // The person is 50 px down a text that is far over the view, and the read of the older page is out.
    scrollTo(50)
    await waitFor(() => {
      expect(asked).toHaveLength(5)
    })
    // They go back to the foot, which is the live end, before the answer comes.
    scrollTo(800)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
    act(() => {
      release()
    })
    await act(async () => {
      await answered()
    })
    await turn()
    // The window has no room for the page, and nobody is away from the newest page: it stays, and the pane follows.
    expect(held()).toEqual(FULL)
    expect(screen.getByTestId('output-scroll')).toHaveAttribute('data-following', 'true')
    expect(asked).toHaveLength(5)
  })
})

describe('a pane that cannot scroll, away from the live end (KR-REQ-13.15)', () => {
  const PAGE = 4096
  /** The pages of the full window of ten pages: the page at the end and the seven before it. */
  const WINDOW = ['8192', '12288', '16384', '20480', '24576', '28672', '32768', '36864']

  /** A page of exactly `PAGE` bytes: `count` rows of eight bytes that begin with `label` (four characters), then repaints. */
  const pageWith = (label: string, count: number): string => {
    const rows = Array.from({ length: count }, (_, row) => `${label}${String(row).padStart(2, '0')}\r\n`).join('')
    return `${rows}${repaints((PAGE - rows.length) / 4)}`
  }

  /** Ten pages that hold repaints and no text, except the pages named, which hold rows. */
  const scene = (rows: Readonly<Record<number, readonly [string, number]>>): string =>
    Array.from({ length: 10 }, (_, index) => {
      const own = rows[index]
      return own === undefined ? repaints(PAGE / 4) : pageWith(own[0], own[1])
    }).join('')

  /** Opens the scene in a pane `view` pixels high, and waits until the fill has ended on a full window of eight pages. */
  async function openWindow(
    host: ReturnType<typeof scripted>,
    rows: Readonly<Record<number, readonly [string, number]>>,
    view: number,
    mount: () => void = () => {
      openFilling(host.port, 8 * PAGE)
    }
  ): Promise<HTMLElement> {
    resized.length = 0
    vi.stubGlobal('ResizeObserver', FakeResizeObserver)
    laidOut(view)
    host.controls.records.appendOutput(SESSION_BUILD, scene(rows))
    mount()
    await waitFor(
      () => {
        expect(held()).toHaveLength(8)
      },
      { timeout: 4000 }
    )
    await turn()
    expect(held()).toEqual(WINDOW)
    // The probe, the page at the end and the seven older pages that the room allowed.
    expect(host.asked).toHaveLength(9)
    return screen.getByTestId('output-scroll')
  }

  /** The pane gets `view` pixels high, and its size observer says so. */
  function resizeTo(view: number): void {
    laidOut(view)
    act(() => {
      for (const each of resized) each()
    })
  }

  /** A person scrolls the pane to `top`, in the text as it is laid out. */
  function personAt(element: HTMLElement, top: number): void {
    act(() => {
      element.scrollTop = top
      fireEvent.scroll(element)
    })
  }

  it('reads the newer pages by itself where a person’s read left a text that fits, and follows at the end', async () => {
    const host = scripted()
    const element = await openWindow(host, { 9: ['row ', 12] }, 400)
    // The pane gets shorter: the text of twelve rows is over it by a little, and the window follows.
    resizeTo(200)
    expect(element.scrollHeight).toBeGreaterThan(element.clientHeight)
    // The person scrolls up ten pixels. The page before the window holds no rows, and the newest page,
    // which holds them all, goes to make room for it.
    personAt(element, element.scrollHeight - element.clientHeight - 10)
    // The text fits the pane now, so no scroll event can bring the person back: the pane reads the page
    // that went, by itself, and follows again.
    await waitFor(
      () => {
        expect(host.asked).toHaveLength(11)
      },
      { timeout: 4000 }
    )
    await waitFor(
      () => {
        expect(held()).toEqual(WINDOW)
      },
      { timeout: 4000 }
    )
    expect(host.asked[9]?.from_cursor).toBe('4096')
    expect(host.asked[10]?.from_cursor).toBe('36864')
    expect(element).toHaveAttribute('data-following', 'true')
    expect(element.scrollTop).toBe(element.scrollHeight)
    await pause()
    expect(host.asked).toHaveLength(11)
  })

  it('reads on to the end, one page at a time, and follows where the pane grows around a reader who had scrolled up', async () => {
    const host = scripted()
    const element = await openWindow(host, { 3: ['old ', 12], 9: ['row ', 12] }, 700)
    resizeTo(200)
    // The person scrolls up twice, near the top of a text that is over the pane: each time the newest page
    // goes to make room for the older one, and the text that stays still overflows.
    personAt(element, 50)
    await waitFor(
      () => {
        expect(held()[0]).toBe('4096')
      },
      { timeout: 4000 }
    )
    personAt(element, 40)
    await waitFor(
      () => {
        expect(held()[0]).toBe('0')
      },
      { timeout: 4000 }
    )
    await turn()
    expect(held()).toEqual(['0', '4096', ...WINDOW.slice(0, 6)])
    expect(element).toHaveAttribute('data-following', 'false')
    expect(host.asked).toHaveLength(11)
    // The pane grows until the whole text fits it: the pages that went are read in turn, to the end.
    resizeTo(700)
    await waitFor(
      () => {
        expect(held()).toEqual(WINDOW)
      },
      { timeout: 4000 }
    )
    expect(host.asked).toHaveLength(13)
    expect(host.asked[11]?.from_cursor).toBe('32768')
    expect(host.asked[12]?.from_cursor).toBe('36864')
    expect(element).toHaveAttribute('data-following', 'true')
  })

  it('leaves a reader who scrolled up in a text that still overflows where they are', async () => {
    const host = holding(11)
    const element = await openWindow(host, { 3: ['old ', 12], 9: ['row ', 12] }, 700)
    resizeTo(200)
    personAt(element, 50)
    await waitFor(
      () => {
        expect(held()[0]).toBe('4096')
      },
      { timeout: 4000 }
    )
    // The second read of the person is held, and answered when the case says.
    personAt(element, 40)
    await waitFor(
      () => {
        expect(host.asked).toHaveLength(11)
      },
      { timeout: 4000 }
    )
    act(() => {
      host.release()
    })
    await act(async () => {
      await host.answered()
    })
    await waitFor(
      () => {
        expect(held()[0]).toBe('0')
      },
      { timeout: 4000 }
    )
    await turn()
    // The text is over the pane still, so the reader has a place to be away from the live end. A change
    // of the pane's size is where the pane looks, and it finds the text over it again.
    resizeTo(250)
    expect(element.scrollHeight).toBeGreaterThan(element.clientHeight)
    await pause()
    expect(host.asked).toHaveLength(11)
    expect(held()).toEqual(['0', '4096', ...WINDOW.slice(0, 6)])
    expect(element).toHaveAttribute('data-following', 'false')
  })

  it('keeps the newest page where the pane grew around the reader while their read was out', async () => {
    const host = holding(10)
    const element = await openWindow(host, { 9: ['row ', 12] }, 400)
    resizeTo(200)
    // The person scrolls up ten pixels of a text that is over the pane: the read of the older page is out.
    personAt(element, element.scrollHeight - element.clientHeight - 10)
    await waitFor(
      () => {
        expect(host.asked).toHaveLength(10)
      },
      { timeout: 4000 }
    )
    // The pane grows until the text fits it, with that read still out: there is nothing left to scroll.
    resizeTo(400)
    expect(element.scrollHeight).toBeLessThanOrEqual(element.clientHeight)
    act(() => {
      host.release()
    })
    await act(async () => {
      await host.answered()
    })
    await pause()
    // Nobody is away from the newest page when the answer comes: it stays, the pane follows, and no read
    // brings a page back.
    expect(held()).toEqual(WINDOW)
    expect(host.asked).toHaveLength(10)
    expect(element).toHaveAttribute('data-following', 'true')
  })

  it('reads the newer pages where the pane was already stranded when its opening began to run', async () => {
    const host = holding(10)
    await host.port.openSession({ sessionId: SESSION_BUILD, grantId: null, opening: 'one' })
    const gated = (running: boolean) => (
      <AppProvider port={host.port}>
        <Capture />
        <RetainedOutput
          sessionId={SESSION_BUILD}
          pageBytes={PAGE}
          windowBytes={8 * PAGE}
          cadenceMs={600_000}
          gate={{ token: 'one', running }}
        />
      </AppProvider>
    )
    const mounted: { view?: ReturnType<typeof render> } = {}
    const element = await openWindow(host, { 9: ['row ', 12] }, 400, () => {
      mounted.view = render(gated(true))
      act(() => {
        captured?.begin(SESSION_BUILD, 'one', null, 0)
      })
    })
    resizeTo(200)
    personAt(element, element.scrollHeight - element.clientHeight - 10)
    await waitFor(
      () => {
        expect(host.asked).toHaveLength(10)
      },
      { timeout: 4000 }
    )
    // The opening stops running while the read of the older page is out, and then the read answers: the
    // newest page goes, the text fits the pane, and the pane reads nothing while the opening is not open.
    mounted.view?.rerender(gated(false))
    act(() => {
      host.release()
    })
    await act(async () => {
      await host.answered()
    })
    await pause()
    expect(held()).toEqual(['4096', ...WINDOW.slice(0, 7)])
    expect(host.asked).toHaveLength(10)
    expect(element).toHaveAttribute('data-following', 'false')
    // The opening runs again. The pane is stranded at the commit in which that happens, and it reads the
    // newest page then, as it does at any other time, and follows.
    mounted.view?.rerender(gated(true))
    await waitFor(
      () => {
        expect(held()).toEqual(WINDOW)
      },
      { timeout: 2000 }
    )
    expect(host.asked).toHaveLength(11)
    expect(host.asked[10]?.from_cursor).toBe('36864')
    expect(element).toHaveAttribute('data-following', 'true')
  })

  it('leaves a reader who scrolled up where they are when the answer to the read of the pane comes', async () => {
    const host = holding(11)
    const element = await openWindow(host, { 9: ['row ', 12] }, 400)
    resizeTo(200)
    // The person scrolls up ten pixels: the newest page goes, the text fits the pane, and the pane reads
    // that page by itself. That read is held.
    personAt(element, element.scrollHeight - element.clientHeight - 10)
    await waitFor(
      () => {
        expect(host.asked).toHaveLength(11)
      },
      { timeout: 4000 }
    )
    // The pane shrinks under the text while the read is out, and the reader scrolls up in it.
    resizeTo(30)
    expect(element.scrollHeight).toBeGreaterThan(element.clientHeight)
    personAt(element, 5)
    act(() => {
      host.release()
    })
    await act(async () => {
      await host.answered()
    })
    await pause()
    // The answer brings the newest page back, and the text is over the pane again: the page is added as
    // any newer page is, the reader is still away from the live end, and they keep their place.
    expect(held()).toEqual(WINDOW)
    expect(element).toHaveAttribute('data-following', 'false')
    expect(element.scrollTop).toBe(5)
  })

  it('repeats a failed read of the pane as the pane’s own, which follows at the end', async () => {
    const host = scripted((call, _params, real, controls) => {
      if (call === 11) controls.setConnected(false)
      return real()
    })
    const element = await openWindow(host, { 9: ['row ', 12] }, 400)
    resizeTo(200)
    personAt(element, element.scrollHeight - element.clientHeight - 10)
    // The read of the pane that brings the newest page back fails.
    expect(await screen.findByText("This session's output could not be read", {}, { timeout: 4000 })).toBeInTheDocument()
    expect(host.asked).toHaveLength(11)
    host.controls.setConnected(true)
    // The pane is asked to look again, as a change of its size asks it: the read that failed is not made
    // again until the person presses Try again, and the banner stays.
    resizeTo(200)
    await pause()
    expect(host.asked).toHaveLength(11)
    expect(screen.getByText("This session's output could not be read")).toBeInTheDocument()
    await userEvent.setup().click(screen.getByRole('button', { name: 'Try again' }))
    // The same read is made again, as the pane's: the pages that went stand again, and the pane follows.
    await waitFor(
      () => {
        expect(held()).toEqual(WINDOW)
      },
      { timeout: 4000 }
    )
    expect(host.asked).toHaveLength(12)
    expect(host.asked[11]?.from_cursor).toBe('36864')
    expect(element).toHaveAttribute('data-following', 'true')
  })
})

describe('the first line of the text the pane draws (KR-REQ-13.15)', () => {
  it('shows the first line of a window that begins at the oldest byte the host keeps', async () => {
    // No height, so that nothing is read for the view and the draw is the opening's alone. The host's
    // output begins at its sixth byte, with the first line the host keeps, and the page at the end
    // begins there: the host has said nothing about a gap, because nothing was asked from before it.
    const { port, controls } = scripted()
    controls.records.appendOutput(SESSION_BUILD, 'gone\r\none line\r\ntwo line\r\n')
    controls.records.forgetOutput(SESSION_BUILD, 6n)
    openFilling(port)
    await waitFor(() => {
      expect(held()).toEqual(['6'])
    })
    expect(screen.queryByTestId('output-gap')).toBeNull()
    expect(screen.getByTestId('output-scroll').textContent).toBe('one line\ntwo line\n')
  })
})
