/**
 * What the field showed at a press that takes the focus from it stays in the draft: marked text that an
 * engine drops at the blur is put back, and text that it commits is left as the engine made it.
 */

import { useRef, useState, type ReactNode } from 'react'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { useCompositionGuard } from '../../src/mobile/session/composition-guard'

afterEach(cleanup)

function Field({ restored }: { readonly restored: string[] }): ReactNode {
  const ref = useRef<HTMLTextAreaElement | null>(null)
  const [text, setText] = useState('')
  const guard = useCompositionGuard(
    ref,
    (value) => {
      restored.push(value)
      setText(value)
    },
    true,
    'one'
  )
  return (
    <>
      <textarea
        ref={ref}
        aria-label="field"
        value={text}
        onChange={(event) => {
          setText(event.target.value)
        }}
      />
      <button type="button" onPointerDown={guard.pressed}>
        opener
      </button>
    </>
  )
}

/** The field with the marked text `marked` after `before`, as an input method leaves it mid-composition. */
function composing(before: string, marked: string): HTMLTextAreaElement {
  const field = screen.getByLabelText<HTMLTextAreaElement>('field')
  field.focus()
  fireEvent.compositionStart(field, { data: '' })
  fireEvent.change(field, { target: { value: before + marked } })
  field.setSelectionRange(before.length + marked.length, before.length + marked.length)
  fireEvent.compositionUpdate(field, { data: marked })
  return field
}

describe('a press that takes the focus from a field in the middle of a composition', () => {
  it('puts back the marked text that the engine dropped at the blur', async () => {
    const restored: string[] = []
    render(<Field restored={restored} />)
    const field = composing('good ', 'mornin')
    fireEvent.pointerDown(screen.getByRole('button', { name: 'opener' }))
    // The engine ends the composition with no text and the field holds what it held before it.
    fireEvent.change(field, { target: { value: 'good ' } })
    fireEvent.compositionEnd(field, { data: '' })
    await waitFor(() => {
      expect(restored).toEqual(['good mornin'])
    })
    expect(field).toHaveValue('good mornin')
  })

  it('leaves the field as it is when the engine committed the marked text, in whatever form', async () => {
    const restored: string[] = []
    render(<Field restored={restored} />)
    const field = composing('good ', 'mornin')
    fireEvent.pointerDown(screen.getByRole('button', { name: 'opener' }))
    fireEvent.change(field, { target: { value: 'good morning' } })
    fireEvent.compositionEnd(field, { data: 'morning' })
    await new Promise<void>((done) => setTimeout(done, 20))
    expect(field).toHaveValue('good morning')
    expect(restored).toEqual([])
  })

  it('does nothing for a press while no composition is in progress', async () => {
    const restored: string[] = []
    render(<Field restored={restored} />)
    const field = screen.getByLabelText<HTMLTextAreaElement>('field')
    fireEvent.change(field, { target: { value: 'plain text' } })
    fireEvent.pointerDown(screen.getByRole('button', { name: 'opener' }))
    fireEvent.change(field, { target: { value: 'plain' } })
    await new Promise<void>((done) => setTimeout(done, 20))
    expect(restored).toEqual([])
  })
})
