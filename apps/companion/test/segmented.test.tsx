/**
 * The tab row's press. A press that begins on a tab and is lifted within the slop of where it began
 * chooses that tab once, also where the row moved under the finger and the click that follows lands
 * on the frame around it; the click that follows a press chooses nothing more; a click with no
 * press before it chooses; a press that moved past the slop, or was cancelled, chooses nothing.
 */

import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { Segmented } from '../src/components/ui'
import { SLOP } from '../src/markdown/link-target'

afterEach(cleanup)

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
    frame: screen.getByTestId('frame')
  }
}

const AT = { clientX: 50, clientY: 20, pointerId: 7, button: 0 }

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

  it('chooses where the lift is within the slop of the press', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerMove(tab, { ...AT, clientX: AT.clientX + SLOP - 1 })
    fireEvent.pointerUp(tab, { ...AT, clientX: AT.clientX + SLOP - 1, clientY: AT.clientY + 1 })
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('chooses nothing where the lift is past the slop of the press, and nor does its click', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, { ...AT, clientX: AT.clientX + SLOP + 1 })
    fireEvent.click(tab, { detail: 1 })
    expect(onChange).not.toHaveBeenCalled()
  })

  it('chooses nothing where the press moved past the slop and came back, and nor does its click', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerMove(tab, { ...AT, clientY: AT.clientY + SLOP + 1 })
    fireEvent.pointerMove(tab, AT)
    fireEvent.pointerUp(tab, AT)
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

  it('chooses nothing at the lift of another pointer than the one that pressed', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, AT)
    fireEvent.pointerUp(tab, { ...AT, pointerId: 8 })
    expect(onChange).not.toHaveBeenCalled()
    fireEvent.pointerUp(tab, AT)
    expect(onChange).toHaveBeenCalledTimes(1)
  })

  it('chooses nothing at the press of a button other than the main one', () => {
    const onChange = vi.fn()
    const { tab } = drawn(onChange)
    fireEvent.pointerDown(tab, { ...AT, button: 2 })
    fireEvent.pointerUp(tab, { ...AT, button: 2 })
    expect(onChange).not.toHaveBeenCalled()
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
})
