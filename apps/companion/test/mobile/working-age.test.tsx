import { act, cleanup, render, screen, within } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { FRESH_FOR_MS } from '../../src/mobile/places/reach'
import { ATTENTION_READ_CADENCE_MS } from '../../src/model/attention'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  vi.useRealTimers()
})

async function advance(ms: number) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms) })
}

async function phone() {
  vi.useFakeTimers({ toFake: ['Date', 'setTimeout', 'clearTimeout', 'setInterval', 'clearInterval'] })
  vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('visible')
  const { port, controls } = fakeHost()
  const id = controls.addWorkingSession()
  render(
    <AppProvider port={port}>
      <MobileApp surface="ios" storage={null} />
    </AppProvider>
  )
  await advance(0)
  const question = () => screen.getByRole('button', { name: /Review\. .*A question is waiting for an answer\./ })
  const review = question()
  const stillWaiting = () => {
    expect(question()).toBe(review)
    expect(review).toBeEnabled()
    expect(review.closest('article')).toHaveTextContent('Session 2')
  }
  const working = () => {
    const rows = within(screen.getByTestId('needs-you-working'))
    expect(rows.getByRole('button', { name: /Session 4.*Working/ })).toHaveAttribute('data-session', id)
  }
  working()
  stillWaiting()
  const held = controls.hold('sessionNumbers')
  await advance(ATTENTION_READ_CADENCE_MS - 1)
  expect(held.count).toBe(0)
  await advance(1)
  expect(held.count).toBe(1)
  return { held, stillWaiting, working }
}

it('expires Working without a reply and keeps the numbered question', async () => {
  const { held, stillWaiting, working } = await phone()
  await advance(FRESH_FOR_MS - ATTENTION_READ_CADENCE_MS)
  working()
  await advance(1)
  expect(held.count).toBe(1)
  stillWaiting()
  expect(screen.queryByTestId('needs-you-working') === null, 'pending summary still says Working').toBe(true)
  await act(async () => held.release())
  working()
  stillWaiting()
})

it('ages a late Working reply from its request and recovers on the next poll', async () => {
  const { held, stillWaiting, working } = await phone()
  await advance(FRESH_FOR_MS + 1)
  expect(held.count).toBe(1)
  await act(async () => held.release())
  stillWaiting()
  expect(screen.queryByTestId('needs-you-working') === null, 'late summary still says Working').toBe(true)
  await advance(ATTENTION_READ_CADENCE_MS - 1)
  expect(screen.queryByTestId('needs-you-working')).toBeNull()
  await advance(1)
  working()
  stillWaiting()
})
