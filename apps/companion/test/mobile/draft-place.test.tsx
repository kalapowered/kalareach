import { cleanup, fireEvent, render, renderHook } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { useDraftPlace } from '../../src/mobile/session/use-draft-place'

afterEach(cleanup)

function composer() {
  const screen = render(<main className="m-main"><textarea defaultValue="check the draft" /><button>Attach</button></main>)
  const main = screen.getByRole('main')
  const field = screen.getByRole('textbox')
  if (!(field instanceof HTMLTextAreaElement)) throw new Error('missing draft field')
  const button = screen.getByRole('button')
  const ref = { current: field }
  main.scrollTop = 330
  let top = 350
  vi.spyOn(main, 'getBoundingClientRect').mockReturnValue(new DOMRect(0, 89, 320, 479))
  vi.spyOn(field, 'getBoundingClientRect').mockImplementation(() => new DOMRect(24, top, 272, 171))
  const { result, rerender } = renderHook(
    ({ files }) => useDraftPlace(ref, true, files),
    { initialProps: { files: 1 } }
  )
  field.focus()
  field.setSelectionRange(7, 7)
  return {
    field, main, button,
    remember: () => result.current(),
    move: (y: number) => { top = y },
    refresh: () => rerender({ files: 2 })
  }
}

it('keeps the visible active field at its earlier height when a new card pushes it below the screen', () => {
  const c = composer()
  c.remember()
  c.move(742)
  c.refresh()
  expect(c.main.scrollTop).toBe(722)
  expect(c.field).toHaveFocus()
  expect([c.field.selectionStart, c.field.selectionEnd]).toEqual([7, 7])
})

for (const reason of ['out of view', 'still visible', 'another control', 'drag', 'wheel', 'new scroll'] as const) {
  it(`leaves the scroll alone on a file refresh with ${reason}`, () => {
    const c = composer()
    if (reason === 'out of view') c.move(650)
    c.remember()
    if (reason === 'another control') c.button.focus()
    if (reason === 'drag') fireEvent.pointerDown(c.main, { pointerId: 1 })
    if (reason === 'wheel') fireEvent.wheel(c.main, { deltaY: -100 })
    if (reason === 'new scroll') c.main.scrollTop = 210
    c.move(reason === 'still visible' ? 360 : 742)
    c.refresh()
    expect(c.main.scrollTop).toBe(reason === 'new scroll' ? 210 : 330)
    expect(reason === 'another control' ? c.button : c.field).toHaveFocus()
  })
}
