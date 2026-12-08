/**
 * A phone screen that throws shows a plain word and a way on, and what stands beside it stays.
 *
 * Each case puts a child that throws under the boundary, as a screen that fails while it draws does.
 * The error's own words stand in for what a session can hold: none of them may reach the screen or
 * the console line.
 */

import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import type { ReactNode } from 'react'
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest'

import { AnnouncementScope } from '../../src/components/announcements'
import { BOUNDARY_LOG, PhoneBoundary } from '../../src/mobile/components/PhoneBoundary'

const WORDS_OF_A_SESSION = 'the build output of a private session'
const TITLE = 'This screen stopped working'
const SENTENCE = 'Your sessions keep running on the computer.'

/** Whether the screen below throws; a case sets it to let a screen draw. */
const fault = { on: true }

function Screen(): ReactNode {
  if (fault.on) throw new Error(WORDS_OF_A_SESSION)
  return <p>The screen is drawn</p>
}

function Other(): ReactNode {
  return <p>The other screen is drawn</p>
}

let written: MockInstance<typeof console.error>

beforeEach(() => {
  fault.on = true
  // The library reports a caught error to the console as well; this keeps the run's output readable.
  written = vi.spyOn(console, 'error').mockImplementation(() => undefined)
})

afterEach(() => {
  written.mockRestore()
})

/** The boundary's own lines among everything written to the console. */
function ours(): readonly unknown[][] {
  return written.mock.calls.filter((call) => call[0] === BOUNDARY_LOG)
}

describe('the phone boundary around a screen', () => {
  it('shows its title, its sentence and its button in place of a child that throws, and no word of the error', () => {
    render(
      <PhoneBoundary form="place" placeKey="sessions">
        <Screen />
      </PhoneBoundary>
    )
    expect(screen.getByRole('heading', { level: 2, name: TITLE })).toBeInTheDocument()
    expect(screen.getByText(SENTENCE)).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument()
    expect(screen.queryByText('The screen is drawn')).not.toBeInTheDocument()
    expect(document.body.textContent).not.toContain(WORDS_OF_A_SESSION)
  })

  it('leaves what stands beside it alone', () => {
    render(
      <>
        <nav aria-label="Bars">the bars</nav>
        <PhoneBoundary form="place" placeKey="sessions">
          <Screen />
        </PhoneBoundary>
      </>
    )
    expect(screen.getByRole('heading', { name: TITLE })).toBeInTheDocument()
    expect(screen.getByRole('navigation', { name: 'Bars' })).toHaveTextContent('the bars')
  })

  it('draws the child anew when Try again is pressed', () => {
    render(
      <PhoneBoundary form="place" placeKey="sessions">
        <Screen />
      </PhoneBoundary>
    )
    fault.on = false
    fireEvent.click(screen.getByRole('button', { name: 'Try again' }))
    expect(screen.getByText('The screen is drawn')).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: TITLE })).not.toBeInTheDocument()
  })

  it('shows the screen of a new key fresh, and not the word about the last one', () => {
    const { rerender } = render(
      <PhoneBoundary form="place" placeKey="sessions">
        <Screen />
      </PhoneBoundary>
    )
    expect(screen.getByRole('heading', { name: TITLE })).toBeInTheDocument()
    rerender(
      <PhoneBoundary form="place" placeKey="hosts">
        <Other />
      </PhoneBoundary>
    )
    expect(screen.getByText('The other screen is drawn')).toBeInTheDocument()
    expect(screen.queryByRole('heading', { name: TITLE })).not.toBeInTheDocument()
  })

  it('writes one console line, with the screen and the component stack and none of the error words', () => {
    render(
      <PhoneBoundary form="place" placeKey="session:abc">
        <Screen />
      </PhoneBoundary>
    )
    const lines = ours()
    expect(lines).toHaveLength(1)
    const [, detail] = lines[0] ?? []
    expect(detail).toMatchObject({ kind: 'Error', place: 'session:abc' })
    expect((detail as { componentStack: string }).componentStack).toContain('Screen')
    expect(JSON.stringify(lines)).not.toContain(WORDS_OF_A_SESSION)
  })

  it('says its title once, through the region of the page', async () => {
    const { container, rerender } = render(
      <AnnouncementScope>
        <PhoneBoundary form="place" placeKey="sessions">
          <Screen />
        </PhoneBoundary>
      </AnnouncementScope>
    )
    const region = container.querySelector('[data-announcements]')
    await waitFor(() => {
      expect(region).toHaveTextContent(`${TITLE}. ${SENTENCE}`)
    })
    rerender(
      <AnnouncementScope>
        <PhoneBoundary form="place" placeKey="sessions">
          <Screen />
        </PhoneBoundary>
      </AnnouncementScope>
    )
    expect(region?.querySelectorAll('p')).toHaveLength(1)
  })
})

describe('the phone boundary around the whole application', () => {
  it('shows Reload, and presses it into the reload that it is given', () => {
    const reload = vi.fn()
    render(
      <PhoneBoundary form="app" reload={reload}>
        <Screen />
      </PhoneBoundary>
    )
    expect(screen.getByRole('heading', { level: 1, name: TITLE })).toBeInTheDocument()
    expect(screen.getByText(SENTENCE)).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Try again' })).not.toBeInTheDocument()
    expect(reload).not.toHaveBeenCalled()
    fireEvent.click(screen.getByRole('button', { name: 'Reload' }))
    expect(reload).toHaveBeenCalledTimes(1)
  })
})
