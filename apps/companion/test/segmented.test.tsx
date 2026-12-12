/**
 * The tab row's press. A press begins on a tab with the primary pointer and chooses the tab where it
 * began, once, where it is lifted within the slop of its point or inside that tab's own box, also where
 * the row moved under the finger and the click that follows lands on the frame or on another tab of the
 * row. A click with no pointer ID uses the time of the lift. A click with no detail (the
 * keyboard, an assistive tool) always chooses; a pointer that is not the press's changes nothing; a
 * press that was cancelled, or lost its capture, or was lifted away from its tab, chooses nothing.
 */

import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { Segmented } from '../src/components/ui'
import { CLICK_WITHIN, SLOP } from '../src/markdown/link-target'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
})

type View = 'conversation' | 'terminal'

function drawn(onChange: (next: View) => void) {
  render(
    <div data-testid="frame">
      <Segmented<View>
        value="conversation"
        label="Views"
        options={[
          { value: 'conversation', label: 'Conversation' },
          { value: 'terminal', label: 'Terminal' }
        ]}
        onChange={onChange}
      />
    </div>
  )
  return {
    tab: screen.getByRole('tab', { name: 'Terminal' }),
    other: screen.getByRole('tab', { name: 'Conversation' }),
    frame: screen.getByTestId('frame')
  }
}

/** The main pointer, which is the primary one: a mouse, or the first finger. */
const AT = { clientX: 50, clientY: 20, pointerId: 7, button: 0, isPrimary: true }

/** A second finger, which is not the primary pointer. */
const SECOND = { clientX: 50, clientY: 20, pointerId: 8, button: 0, isPrimary: false }

/** The box of a tab on a screen: jsdom draws no layout, so a case that needs a box gives one. */
function boxOf(tab: HTMLElement, left: number, right: number): void {
  vi.spyOn(tab, 'getBoundingClientRect').mockReturnValue({
    left,
    right,
    top: 0,
    bottom: 40,
    width: right - left,
    height: 40,
    x: left,
    y: 0,
    toJSON: () => ({})
  })
}

describe('a press on a tab', () => {
  it('chooses the tab once where the row moved under the finger and the click lands on the frame', () => {
    const onChange = vi.fn()
    const { tab, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    // The row moves: the lift is the tab's (it holds the pointer), the click is the frame's.
    fireEvent.pointerUp(tab, AT)
    fireEvent.click(frame, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('chooses the tab once where the press is followed by its own click, and not twice', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('chooses once where the click of the press lands on another tab of the row', () => {
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    // An engine that finds the target of a touch's click after the row moved sends it to the next tab.
    fireEvent.click(other, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('accepts another touch at the same point and still recognises the first touch’s click', () => {
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    const touch = { ...AT, pointerType: 'touch', bubbles: true, detail: 1 }
    fireEvent.pointerDown(tab, touch)
    fireEvent.pointerUp(tab, touch)
    fireEvent(other, new PointerEvent('click', { ...touch, pointerId: AT.pointerId + 1 }))
    expect(onChange.mock.calls).toEqual([['terminal'], ['conversation']])
    fireEvent(tab, new PointerEvent('click', touch))
    expect(onChange.mock.calls).toEqual([['terminal'], ['conversation']])
  })

  it('recognises a late click from the same pointer even on a different tab', () => {
    let now = 1_000
    vi.spyOn(performance, 'now').mockImplementation(() => now)
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    const mouse = { ...AT, pointerType: 'mouse' }
    fireEvent.pointerDown(tab, mouse)
    fireEvent.pointerUp(tab, mouse)
    now += CLICK_WITHIN + 1
    fireEvent(other, new PointerEvent('click', { ...mouse, bubbles: true, detail: 1 }))
    expect(onChange.mock.calls).toEqual([['terminal']])
  })

  it('keeps a keyboard or assistive activation separate from a pointer click still to come', () => {
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    fireEvent(other, new PointerEvent('click', { bubbles: true, pointerId: -1, detail: 1 }))
    fireEvent.click(other, { detail: 0 })
    fireEvent(tab, new PointerEvent('click', { ...AT, bubbles: true, detail: 1 }))
    expect(onChange.mock.calls).toEqual([['terminal'], ['conversation'], ['conversation']])
  })

  it('ends the match when the mouse presses again outside the row', () => {
    const onChange = vi.fn()
    const { tab, other, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    fireEvent.pointerDown(frame, AT)
    fireEvent.pointerUp(frame, AT)
    fireEvent(other, new PointerEvent('click', { ...AT, bubbles: true, detail: 1 }))
    expect(onChange.mock.calls).toEqual([['terminal'], ['conversation']])
  })

  it('chooses again at the next click that has no press before it', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    fireEvent.click(tab, { detail: 1 })
    // The keyboard's Enter or Space, or an assistive tool: a click with no pointer behind it.
    fireEvent.click(tab)
    expect(onChange).toHaveBeenCalledTimes(2)
  })

  it('chooses again at a second click with a detail, as the first click ended the press’s record', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
    // The first click after the lift is the press’s own and chooses nothing.
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
    // The second click is its own act, soon after the lift as it is: a person who taps the tab again.
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(2)
    expect(onChange).toHaveBeenLastCalledWith('terminal')
  })

  it('chooses at a click with no detail after a press whose own click went to the frame', () => {
    const onChange = vi.fn()
    const { tab, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    fireEvent.click(frame, { detail: 1 })
    // A click of the keyboard is a click of its own, which no press owns.
    fireEvent.click(tab, { detail: 0 })
    expect(onChange).toHaveBeenCalledTimes(2)
  })

  it('treats a click with a detail as its own act once the time for the click of a lift is over', () => {
    let now = 1_000
    vi.spyOn(performance, 'now').mockImplementation(() => now)
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    // The press's own click never came: a click that comes late is a person who taps the tab again, or
    // a script, and is a new act.
    now += CLICK_WITHIN + 1
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(2)
  })

  it('ends the record at the first click anywhere after the lift, and the click on a tab at once after it chooses', () => {
    const onChange = vi.fn()
    const { tab, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
    // The engine sent the press's click to an element outside the row.
    fireEvent.click(frame, { detail: 1 })
    expect(onChange, 'that click chooses nothing').toHaveBeenCalledTimes(1)
    // A click with a detail on a tab, at once after it, is a person's act and is not swallowed.
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(2)
    expect(onChange).toHaveBeenLastCalledWith('terminal')
  })

  it('ends the record at a click anywhere that has no detail too, and a click on a tab after it chooses', () => {
    const onChange = vi.fn()
    const { tab, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    fireEvent.click(frame, { detail: 0 })
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(2)
  })

  it('chooses at the next click on a tab where the first click of the lift went to another tab', () => {
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    fireEvent.click(other, { detail: 1 })
    expect(onChange, 'the click of the press, on another tab').toHaveBeenCalledTimes(1)
    fireEvent.click(other, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(2)
    expect(onChange).toHaveBeenLastCalledWith('conversation')
  })

  it('still takes the click of a lift as the press’s own at the end of the time for it', () => {
    let now = 1_000
    vi.spyOn(performance, 'now').mockImplementation(() => now)
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    now += CLICK_WITHIN
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('chooses where the lift is within the slop of the press', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerMove(tab, { ...AT, clientX: AT.clientX + SLOP - 1 })
    fireEvent.pointerUp(tab, { ...AT, clientX: AT.clientX + SLOP - 1, clientY: AT.clientY + 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('chooses the tab where the press began where the lift is heard on the next tab within the slop, and no capture holds it', () => {
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    // The stand-in of the browser holds no capture: the lift reaches the tab that lies under it.
    fireEvent.pointerUp(other, { ...AT, clientX: AT.clientX + SLOP - 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('chooses the tab where a mouse that moved past the slop is released inside it', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    boxOf(tab, 0, 200)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerMove(tab, { ...AT, clientX: AT.clientX + 5 * SLOP })
    fireEvent.pointerUp(tab, { ...AT, clientX: AT.clientX + 5 * SLOP })
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('chooses where the press moved past the slop and came back to where it began', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerMove(tab, { ...AT, clientY: AT.clientY + SLOP + 1 })
    fireEvent.pointerMove(tab, AT)
    fireEvent.pointerUp(tab, AT)
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('chooses nothing where the lift is past the slop of the press and outside its tab, and nor does its click', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    boxOf(tab, 0, 60)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, { ...AT, clientX: AT.clientX + SLOP + 1 })
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).not.toHaveBeenCalled()
  })

  it('chooses nothing where the platform cancels the press, and a lift after it chooses nothing', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerCancel(tab, AT)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).not.toHaveBeenCalled()
  })

  it('chooses nothing where the press loses its capture before the lift', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.lostPointerCapture(tab, AT)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).not.toHaveBeenCalled()
  })

  it('keeps the press’s click as its own where the capture is let go of after the lift', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    // The engine lets go of the capture of a lifted pointer; the click follows.
    fireEvent.lostPointerCapture(tab, AT)
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('chooses nothing at the lift of another pointer than the one that pressed', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, { ...AT, pointerId: 9 })
    expect(onChange).not.toHaveBeenCalled()
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('changes nothing at the cancel of another pointer than the one that pressed', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerCancel(tab, SECOND)
    fireEvent.lostPointerCapture(tab, SECOND)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('chooses nothing at the press and the lift of a second finger', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, SECOND)
    fireEvent.pointerUp(tab, SECOND)
    expect(onChange).not.toHaveBeenCalled()
  })

  it('keeps the first finger’s press where a second finger presses another tab and lifts', () => {
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerDown(other, SECOND)
    fireEvent.pointerUp(other, SECOND)
    expect(onChange).not.toHaveBeenCalled()
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('chooses nothing at the press of a button other than the main one', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, { ...AT, button: 2 })
    fireEvent.pointerUp(tab, { ...AT, button: 2 })
    expect(onChange).not.toHaveBeenCalled()
  })

  it('ends the earlier press, and the click that it was owed, at a press with another button', () => {
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
    // The primary pointer presses again with its other button, before the click of the first press comes.
    fireEvent.pointerDown(other, { ...AT, button: 2 })
    // The first press owes no click now: this one is a click of its own.
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(2)
    expect(onChange).toHaveBeenLastCalledWith('terminal')
  })

  it('chooses nothing at a second lift of the pointer after its lift', () => {
    const onChange = vi.fn()
    const { tab, other } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
    // The same pointer number is heard again, on the tab and on another one, before any click.
    fireEvent.pointerUp(tab, AT)
    fireEvent.pointerUp(other, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
  })
})

describe('a press whose lift no tab heard', () => {
  it('chooses nothing at a release of the same pointer inside the tab, after a lift off the row', () => {
    const onChange = vi.fn()
    const { tab, frame } = drawn(onChange)
    // The stand-in of the browser holds no capture: the lift falls where the finger is, off the row.
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(frame, AT)
    // A mouse keeps its pointer number: a release inside the first tab later is no lift of that press.
    fireEvent.pointerUp(tab, AT)
    expect(onChange).not.toHaveBeenCalled()
  })

  it('chooses nothing at a release of the same pointer inside the tab, after a press outside the row', () => {
    const onChange = vi.fn()
    const { tab, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    // No lift was heard, and the next press of the primary pointer begins elsewhere.
    fireEvent.pointerDown(frame, AT)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).not.toHaveBeenCalled()
  })

  it('chooses nothing at the release inside the first tab, after a lift and a press outside the row', () => {
    const onChange = vi.fn()
    const { tab, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(frame, AT)
    fireEvent.pointerDown(frame, AT)
    fireEvent.pointerUp(tab, AT)
    expect(onChange).not.toHaveBeenCalled()
  })

  it('keeps the press where a second finger presses and lifts outside the row', () => {
    const onChange = vi.fn()
    const { tab, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerDown(frame, SECOND)
    fireEvent.pointerUp(frame, SECOND)
    expect(onChange).not.toHaveBeenCalled()
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('still chooses where the lift is heard by a tab and the click goes to the frame', () => {
    const onChange = vi.fn()
    const { tab, other, frame } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(other, AT)
    fireEvent.click(frame, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })
})

describe('the listener of the document', () => {
  /** The calls that put a press event's listener on the document or took it off, and the ones that stand now. */
  function standingOnDocument(): () => unknown[] {
    type Call = [type: string, listener: unknown, options?: unknown]
    const add = vi.spyOn(document, 'addEventListener')
    const remove = vi.spyOn(document, 'removeEventListener')
    const ours = (call: Call): boolean => ['pointerdown', 'pointerup', 'click'].includes(call[0])
    return () => {
      const held = (add.mock.calls as unknown as Call[]).filter(ours)
      for (const gone of (remove.mock.calls as unknown as Call[]).filter(ours)) {
        const at = held.findIndex(
          (each) => each[0] === gone[0] && each[1] === gone[1] && Boolean(each[2]) === Boolean(gone[2])
        )
        if (at >= 0) held.splice(at, 1)
      }
      return [...new Set(held.map((each) => each[1]))]
    }
  }

  it('stands only while a record stands, and is one listener', () => {
    const standing = standingOnDocument()
    const { tab, frame } = drawn(vi.fn())
    expect(standing(), 'none before a press').toHaveLength(0)
    fireEvent.pointerDown(tab, AT)
    expect(standing(), 'one while the record stands').toHaveLength(1)
    // A second press ends the record and begins another: still one.
    fireEvent.pointerDown(tab, AT)
    expect(standing()).toHaveLength(1)
    fireEvent.pointerUp(frame, AT)
    expect(standing(), 'none where the record ended at a lift that no tab heard').toHaveLength(0)
  })

  it('is taken off where the click of a lift ends the record', () => {
    const standing = standingOnDocument()
    const { tab } = drawn(vi.fn())
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, AT)
    expect(standing(), 'one for the click that is owed').toHaveLength(1)
    fireEvent.click(tab, { detail: 1 })
    expect(standing()).toHaveLength(0)
  })

  it('is taken off where a cancel ends the record', () => {
    const standing = standingOnDocument()
    const { tab } = drawn(vi.fn())
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerCancel(tab, AT)
    expect(standing()).toHaveLength(0)
  })

  it('is taken off where the row goes while a record stands', () => {
    const standing = standingOnDocument()
    const { tab } = drawn(vi.fn())
    fireEvent.pointerDown(tab, AT)
    expect(standing()).toHaveLength(1)
    cleanup()
    expect(standing()).toHaveLength(0)
  })
})

describe('a click on a tab with no press before it', () => {
  it('chooses the tab', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.click(tab)
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('chooses the tab after a press that was cancelled', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerCancel(tab, AT)
    fireEvent.click(tab)
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('chooses the tab at a click with a detail after a press that was neither lifted nor cancelled, as no lift gave the click away', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
    expect(onChange).toHaveBeenCalledWith('terminal')
  })

  it('chooses the tab with a detail after a press that was cancelled', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerCancel(tab, AT)
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
  })
})
