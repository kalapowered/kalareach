/**
 * Where the reader is in an empty conversation. A reader who scrolls away from the end of a log that holds no row is
 * kept where they scrolled to, and no change of size or of rows takes them back to the end until a row arrives. The
 * mark of that reader belongs to one log: another opening or session is another log.
 */

import type { ReactNode } from 'react'
import { act, render, renderHook, screen } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import type { OwnSend } from '../../src/mobile/model/stream'
import { Stream } from '../../src/mobile/session/Stream'
import { useStreamKeeper } from '../../src/mobile/session/stream-keeper'
import { useReaderPlace } from '../../src/mobile/session/use-place'

/** What the pane measures: jsdom has no layout, so the cases give it these. */
const CLIENT = 400
const SCROLL = 1000
/** Where a reader who has left the end stands. */
const AWAY = 100

interface Props {
  readonly keepTop?: boolean
  readonly commandScope?: string
  readonly ids: readonly string[]
  readonly rowsKey: string
  readonly scope: string
}

afterEach(() => {
  document.body.replaceChildren()
})

/** A pane that scrolls a stream, with the measures that a layout would give it, and the hook drawn in it. */
function mounted(props: Props) {
  const pane = document.createElement('div')
  pane.className = 'm-pane'
  const stream = document.createElement('div')
  pane.append(stream)
  document.body.append(pane)
  let top = 0
  Object.defineProperty(pane, 'scrollTop', {
    configurable: true,
    get: () => top,
    set: (value: number) => {
      top = value
    }
  })
  Object.defineProperty(pane, 'clientHeight', { configurable: true, get: () => CLIENT })
  Object.defineProperty(pane, 'scrollHeight', { configurable: true, get: () => SCROLL })
  const root = { current: stream }
  const hook = renderHook(
    (now: Props) => {
      const keeper = useStreamKeeper()
      const place = useReaderPlace({
        root,
        keeper,
        ids: now.ids,
        messages: new Set<string>(),
        sendCount: 0,
        keepTop: now.keepTop ?? false,
        commandScope: now.commandScope ?? null,
        rowsKey: now.rowsKey,
        scope: now.scope
      })
      return { keeper, place }
    },
    { initialProps: props }
  )
  return {
    hook,
    pane,
    stream,
    /** Where the pane stands. */
    top: () => top,
    /** The pane moves, and no scroll event says so. */
    moveTo: (value: number) => {
      top = value
    },
    /** The reader scrolls away from the end: the pane moves and says so. */
    scrollAway: () => {
      top = AWAY
      act(() => {
        pane.dispatchEvent(new Event('scroll'))
      })
    }
  }
}

describe('a touch on a control that leaves the conversation', () => {
  const log = { ids: ['first'], rowsKey: 'first', scope: 'opening-a' }
  function start(ids: string[] = log.ids) {
    const stage = mounted({ ...log, ids })
    const button = document.createElement('button')
    stage.stream.append(button)
    return { ...stage, button, pinned: () => stage.hook.result.current.keeper.view.pinned }
  }

  function pointer(node: HTMLElement, type: string, id: number, pointerType = 'touch') {
    act(() => {
      node.dispatchEvent(new PointerEvent(type, { bubbles: true, pointerType, pointerId: id }))
    })
  }

  function touch(node: HTMLElement, type: string, changed: number[], active: number[]) {
    const event = Object.assign(new Event(type, { bubbles: true, cancelable: true }), {
      changedTouches: changed.map(identifier => ({ identifier, target: node })),
      touches: active.map(identifier => ({ identifier }))
    })
    act(() => { node.dispatchEvent(event) })
    expect(event.defaultPrevented).toBe(false)
  }

  for (const end of ['touchend', 'touchcancel']) {
    it('resumes at the end after ' + end + ' on the removed button', () => {
      const { button, pinned } = start()
      pointer(button, 'pointerdown', 17)
      touch(button, 'touchstart', [7], [7])
      pointer(button, 'pointerup', 17)
      button.remove()
      expect(pinned()).toBe('first')
      touch(button, end, [7], [])
      expect(pinned()).toBeNull()
    })
  }

  it('keeps a reader above the end in place through release and new replies', () => {
    const { button, hook, moveTo, pinned, top } = start()
    pointer(button, 'pointerdown', 17)
    touch(button, 'touchstart', [7], [7])
    pointer(button, 'pointercancel', 17)
    moveTo(SCROLL - CLIENT - 9)
    button.remove()
    touch(button, 'touchend', [7], [])
    hook.rerender({ ...log, ids: ['first', 'reply'], rowsKey: 'next' })
    expect(pinned()).toBe('first')
    expect(top()).toBe(SCROLL - CLIENT - 9)
  })

  it('releases only the matching finger on the original target after a pan', () => {
    const { button, stream, pinned } = start()
    pointer(stream, 'pointerdown', 17)
    touch(stream, 'touchstart', [7], [7])
    pointer(button, 'pointerdown', 18)
    touch(button, 'touchstart', [8], [7, 8])
    pointer(stream, 'pointercancel', 17)
    pointer(button, 'pointercancel', 18)
    touch(button, 'touchend', [7], [7, 8])
    button.remove()
    touch(button, 'touchcancel', [8], [7])
    expect(pinned()).toBe('first')
    touch(stream, 'touchend', [17], [7])
    expect(pinned()).toBe('first')
    touch(stream, 'touchend', [7], [])
    expect(pinned()).toBeNull()
  })

  it('waits for both fingers on one removed control', () => {
    const { button, pinned } = start()
    pointer(button, 'pointerdown', 17)
    touch(button, 'touchstart', [7, 8], [7, 8])
    pointer(button, 'pointerup', 17)
    button.remove()
    touch(button, 'touchend', [7], [8])
    expect(pinned()).toBe('first')
    touch(button, 'touchend', [8], [])
    expect(pinned()).toBeNull()
  })

  it('releases a joint cancellation without waiting for a finger outside the pane', () => {
    const { button, pinned } = start()
    pointer(button, 'pointerdown', 17)
    touch(button, 'touchstart', [7, 8], [5, 7, 8])
    pointer(button, 'pointercancel', 17)
    button.remove()
    touch(button, 'touchcancel', [7, 8], [5])
    expect(pinned()).toBeNull()
  })

  it('can resume after a scroll back to the end when the first touch met an empty log', () => {
    const { button, hook, pane, moveTo, scrollAway, pinned } = start([])
    pointer(button, 'pointerdown', 17)
    touch(button, 'touchstart', [7], [7])
    pointer(button, 'pointerup', 17)
    button.remove()
    touch(button, 'touchend', [7], [])
    hook.rerender({ ...log, rowsKey: 'reply' })
    scrollAway()
    expect(pinned()).toBe('first')
    moveTo(SCROLL - CLIENT)
    act(() => { pane.dispatchEvent(new Event('scroll')) })
    expect(pinned()).toBeNull()
  })

  it('ignores the previous target when a later touch reuses the identifier', () => {
    const { button, stream, pinned } = start()
    pointer(button, 'pointerdown', 17)
    touch(button, 'touchstart', [7], [7])
    pointer(button, 'pointerup', 17)
    button.remove()
    pointer(stream, 'pointerdown', 18)
    touch(stream, 'touchstart', [7], [7])
    pointer(stream, 'pointerup', 18)
    touch(button, 'touchend', [7], [])
    expect(pinned()).toBe('first')
    touch(stream, 'touchend', [7], [])
    expect(pinned()).toBeNull()
  })

  it('forgets a missing release when a new touch starts alone', () => {
    const { button, stream, pinned } = start()
    pointer(button, 'pointerdown', 17)
    touch(button, 'touchstart', [7], [7])
    pointer(button, 'pointerup', 17)
    button.remove()
    pointer(stream, 'pointerdown', 18)
    touch(stream, 'touchstart', [8], [8])
    pointer(stream, 'pointerup', 18)
    touch(stream, 'touchend', [8], [])
    expect(pinned()).toBeNull()
  })

  it('does not let the mouse or another pointer end a touch', () => {
    const { button, pinned } = start()
    pointer(button, 'pointerdown', 1, 'mouse')
    expect(pinned()).toBeNull()
    pointer(button, 'pointerdown', 17)
    pointer(button, 'pointerup', 1, 'mouse')
    pointer(button, 'pointerup', 18)
    expect(pinned()).toBe('first')
    pointer(button, 'pointerup', 17)
    expect(pinned()).toBeNull()
  })

  it('tracks only the touches for this target in a shared list', () => {
    const { button, pinned } = start()
    const outside = document.createElement('button')
    pointer(button, 'pointerdown', 17)
    const fingers = [{ identifier: 7, target: button }, { identifier: 8, target: outside }]
    const event = Object.assign(new Event('touchstart', { bubbles: true }), { touches: fingers, changedTouches: fingers })
    act(() => { button.dispatchEvent(event) })
    pointer(button, 'pointerup', 17)
    button.remove()
    const other = Object.assign(new Event('touchend'), { touches: fingers, changedTouches: [{ identifier: 7, target: outside }] })
    act(() => { button.dispatchEvent(other) })
    expect(pinned()).toBe('first')
    touch(button, 'touchend', [7], [8])
    expect(pinned()).toBeNull()
  })

  it('stops listening on the detached target when the stream unmounts', () => {
    const { button, hook } = start()
    touch(button, 'touchstart', [7], [7])
    button.remove()
    hook.unmount()
    for (const type of ['touchend', 'touchcancel']) {
      const event = new Event(type, { bubbles: true })
      let reads = 0
      Object.defineProperty(event, 'changedTouches', { get: () => {
        reads += 1
        return [{ identifier: 7, target: button }]
      } })
      button.dispatchEvent(event)
      expect(reads).toBe(0)
    }
  })
})

describe('a scroll event before the pane reports its new height', () => {
  for (const source of ['clamp', 'wheel', 'focused pane', 'different distance'] as const) {
    it(`keeps the right place as the command list shrinks and the heading wraps, ${source}`, () => {
      const log = { ids: ['reply'], rowsKey: 'reply', scope: 'opening-a', commandScope: 'agent-a' }
      const stage = mounted(log)
      const list = document.createElement('ul')
      list.className = 'm-palette-commands'
      stage.stream.append(list)
      let height = 181.484375
      list.getBoundingClientRect = () => new DOMRect(0, 0, 272, height)
      const pane = stage.pane
      Object.defineProperty(pane, 'scrollTop', {
        get: () => stage.top(),
        set: (value: number) => stage.moveTo(Math.min(value, pane.scrollHeight - pane.clientHeight))
      })
      Object.defineProperty(pane, 'clientHeight', { get: () => 442 })
      Object.defineProperty(pane, 'scrollHeight', { get: () => 1898 })
      stage.hook.rerender({ ...log, rowsKey: 'commands' })
      expect(stage.top()).toBe(1456)

      // WebKit reports the shorter end only after the name has taken a second line.
      if (source === 'wheel') pane.dispatchEvent(new WheelEvent('wheel', { deltaY: -52 }))
      if (source === 'focused pane') {
        pane.tabIndex = -1
        pane.focus()
      }
      height = 129.125
      const top = source === 'different distance' ? 1390 : 1404
      stage.moveTo(top)
      Object.defineProperty(pane, 'clientHeight', { get: () => 448 })
      Object.defineProperty(pane, 'scrollHeight', { get: () => 1902 })
      act(() => { pane.dispatchEvent(new Event('scroll')) })
      expect(stage.hook.result.current.keeper.view.pinned).toBe(source === 'clamp' ? null : 'reply')
      stage.hook.rerender({ ...log, rowsKey: 'named' })
      expect(stage.top()).toBe(source === 'clamp' ? 1454 : top)
    })
  }

  for (const distance of [8, 9]) {
    it(`keeps the reader’s choice ${String(distance)} px from the previous end`, () => {
      const log = { ids: ['first'], rowsKey: 'first', scope: 'opening-a' }
      const stage = mounted(log)
      const top = SCROLL - CLIENT - distance
      stage.moveTo(top)
      Object.defineProperty(stage.pane, 'clientHeight', { get: () => CLIENT - 60 })
      act(() => {
        stage.pane.dispatchEvent(new Event('scroll'))
      })
      expect(stage.hook.result.current.keeper.view.pinned).toBe(distance === 8 ? null : 'first')
      stage.hook.rerender({ ...log, ids: ['first', 'next'], rowsKey: 'next' })
      expect(stage.top()).toBe(distance === 8 ? SCROLL : top)
    })
  }
})

describe('an engine that takes the page’s last write back', () => {
  /** The pane stands where it did before the page's write, and a scroll event says that it moved. */
  const takenBack = (stage: ReturnType<typeof mounted>) => {
    stage.moveTo(0)
    act(() => {
      stage.pane.dispatchEvent(new Event('scroll'))
    })
  }

  it('is answered with the write again, and the stream goes on following', () => {
    const stage = mounted({ ids: ['first'], rowsKey: 'first', scope: 'opening-a' })
    expect(stage.top()).toBe(SCROLL)
    takenBack(stage)
    expect(stage.top()).toBe(SCROLL)
    expect(stage.hook.result.current.keeper.view.pinned).toBeNull()
  })

  it('is answered twice for one write, and then the move is the reader’s', () => {
    const stage = mounted({ ids: ['first'], rowsKey: 'first', scope: 'opening-a' })
    for (let again = 0; again < 2; again += 1) {
      takenBack(stage)
      expect(stage.top()).toBe(SCROLL)
    }
    takenBack(stage)
    expect(stage.top()).toBe(0)
    expect(stage.hook.result.current.keeper.view.pinned).toBe('first')
  })
})

describe('the place of a reader who has left the end of an empty log', () => {
  const empty = { ids: [], rowsKey: 'none', scope: 'opening-a' }
  const ready = { ...empty, keepTop: true }

  it('opens on late choices once and follows the first message', () => {
    const stage = mounted(empty)
    expect(stage.top()).toBe(SCROLL)
    stage.hook.rerender(ready)
    expect(stage.top()).toBe(0)
    stage.scrollAway()
    stage.hook.rerender({ ...ready, rowsKey: 'update' })
    expect(stage.top()).toBe(AWAY)
    stage.hook.rerender({ ...empty, ids: ['first'], rowsKey: 'first' })
    expect(stage.top()).toBe(SCROLL)
  })

  it('keeps a manual scroll before choices arrive', () => {
    const stage = mounted(empty)
    stage.scrollAway()
    stage.hook.rerender(ready)
    expect(stage.top()).toBe(AWAY)
  })

  it('keeps the focused control in place when choices arrive', () => {
    const stage = mounted(empty)
    const pictures = document.createElement('button')
    stage.stream.append(pictures)
    pictures.focus()
    stage.hook.rerender(ready)
    expect(document.activeElement).toBe(pictures)
    expect(stage.top()).toBe(SCROLL)
  })

  it('takes_the_reader_to_the_end_at_the_next_settle_where_the_scope_changes_while_the_mark_stands', () => {
    const stage = mounted({ ids: [], rowsKey: 'none', scope: 'opening-a' })
    expect(stage.top(), 'the stream opens at its end').toBe(SCROLL)
    stage.scrollAway()
    expect(stage.top(), 'the reader is kept where they scrolled to').toBe(AWAY)
    // Another opening of the log, and a row of the device's own that settles the place: the mark does not go with it.
    stage.hook.rerender({ ids: [], rowsKey: 'sent', scope: 'opening-b' })
    expect(stage.top()).toBe(SCROLL)
  })

  it('keeps_the_mark_where_the_view_changes_inside_one_scope', () => {
    const stage = mounted({ ids: [], rowsKey: 'none', scope: 'opening-a' })
    stage.scrollAway()
    expect(stage.top()).toBe(AWAY)
    // The view of the window changes and the rows that are drawn change: it is the same log, and the reader stays.
    act(() => {
      stage.hook.result.current.keeper.setView((view) => ({ ...view, pages: view.pages + 1 }))
    })
    stage.hook.rerender({ ids: [], rowsKey: 'sent', scope: 'opening-a' })
    expect(stage.top()).toBe(AWAY)
  })

  it('clears_the_mark_where_the_first_row_arrives', () => {
    const stage = mounted({ ids: [], rowsKey: 'none', scope: 'opening-a' })
    stage.scrollAway()
    expect(stage.top()).toBe(AWAY)
    stage.hook.rerender({ ids: ['row-1'], rowsKey: '1|row-1|row-1', scope: 'opening-a' })
    expect(stage.top(), 'the row takes the reader to the end').toBe(SCROLL)
    // The pane moves with no scroll event of the reader's, and the log is empty again: the row cleared the mark, so
    // the next settle takes the pane to the end.
    stage.moveTo(AWAY)
    stage.hook.rerender({ ids: [], rowsKey: 'none', scope: 'opening-a' })
    expect(stage.top()).toBe(SCROLL)
  })
})

/** The stream of a session that holds no row of the host's log, in a pane, drawn under `opening`. */
function Drawn({ opening, sends }: { readonly opening: string; readonly sends: readonly OwnSend[] }): ReactNode {
  const keeper = useStreamKeeper()
  return (
    <div className="m-pane" data-testid="pane">
      <Stream
        items={[]}
        sends={sends}
        aim={null}
        earlierRun={false}
        caption={null}
        notes={[]}
        panel={null}
        foot={null}
        emptyWords={null}
        openLink={() => undefined}
        session="session-a"
        opening={opening}
        over={false}
        keeper={keeper}
      />
    </div>
  )
}

/** A message that this device sent, which changes the rows of the stream and adds no row of the host's log. */
const SENT: OwnSend = {
  localId: 'sent',
  text: 'one',
  state: 'applied',
  error: null,
  createdAtMs: 1,
  shown: { after: null, files: false, queued: false }
}

describe('the place of a reader in the stream, by the opening that it draws', () => {
  it('takes_the_reader_to_the_end_at_the_next_settle_where_the_opening_changes_while_the_mark_stands', () => {
    const { port } = fakeHost()
    const tree = (opening: string, sends: readonly OwnSend[]): ReactNode => (
      <AppProvider port={port}>
        <Drawn opening={opening} sends={sends} />
      </AppProvider>
    )
    const view = render(tree('opening-a', [SENT]))
    // jsdom has no layout: the pane is given the measures that a layout would give it, and a scroll of the reader's.
    const pane = screen.getByTestId('pane')
    let top = 0
    Object.defineProperty(pane, 'scrollTop', {
      configurable: true,
      get: () => top,
      set: (value: number) => {
        top = value
      }
    })
    Object.defineProperty(pane, 'clientHeight', { configurable: true, get: () => CLIENT })
    Object.defineProperty(pane, 'scrollHeight', { configurable: true, get: () => SCROLL })
    top = AWAY
    act(() => {
      pane.dispatchEvent(new Event('scroll'))
    })
    expect(top, 'the reader is kept where they scrolled to').toBe(AWAY)
    // Kills the mutant that gives the hook `scope: session` alone (Stream.tsx), which leaves the mark standing across openings.
    // Another opening of the session and no new send (the count stays one, so no send takes the reader to the end); the
    // device's own row changes, which settles the place: the mark does not go with the opening.
    view.rerender(tree('opening-b', [{ ...SENT, localId: 'sent-2' }]))
    expect(top, 'the next settle takes the reader to the end').toBe(SCROLL)
  })
})
