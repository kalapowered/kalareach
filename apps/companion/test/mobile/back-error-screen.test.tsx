/**
 * The platform's Back on the application's error screen.
 *
 * The stack of open surfaces stands outside the application's error boundary. When the shell throws,
 * the screen with the Reload button replaces it and nothing is open on it, so the Back sends the
 * application to the background, once, as it does on any screen with nothing open.
 */

import { act, render, screen } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { Shell } from '../../src/mobile/entry'

// A shell that throws while it draws, as the one that stood here fails when it breaks.
vi.mock('../../src/mobile/MobileApp', () => ({
  MobileApp: (): never => {
    throw new Error('the shell fails while it draws')
  }
}))

let written: MockInstance<typeof console.error>

beforeEach(() => {
  // The library reports a caught error to the console as well; this keeps the run's output readable.
  written = vi.spyOn(console, 'error').mockImplementation(() => undefined)
})

afterEach(() => {
  written.mockRestore()
})

describe('the Back on the application’s error screen', () => {
  it('sends the application to the background, once, and closes nothing', () => {
    const { port, controls } = fakeHost()
    render(
      <AppProvider port={port}>
        <Shell surface="android" firstRun={false} />
      </AppProvider>
    )
    expect(screen.getByRole('button', { name: 'Reload' })).toBeInTheDocument()
    expect(controls.appLeft.count).toBe(0)
    act(() => {
      controls.pressBack()
    })
    expect(controls.appLeft.count).toBe(1)
    expect(screen.getByRole('button', { name: 'Reload' })).toBeInTheDocument()
  })
})
