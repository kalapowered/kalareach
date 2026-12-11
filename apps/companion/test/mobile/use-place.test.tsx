/**
 * Where the reader is in an empty conversation. A reader who scrolls away from the end of a log that holds no row is
 * kept where they scrolled to, and no change of size or of rows takes them back to the end until a row arrives. The
 * mark of that reader belongs to one log: another opening or session is another log.
 */

import { act, renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { useStreamKeeper } from '../../src/mobile/session/stream-keeper'
import { useReaderPlace } from '../../src/mobile/session/use-place'

/** What the pane measures: jsdom has no layout, so the cases give it these. */
const CLIENT = 400
const SCROLL = 1000
/** Where a reader who has left the end stands. */
const AWAY = 100

interface Props {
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
        rowsKey: now.rowsKey,
        scope: now.scope
      })
      return { keeper, place }
    },
    { initialProps: props }
  )
  return {
    hook,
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

describe('the place of a reader who has left the end of an empty log', () => {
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
