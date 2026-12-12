/**
 * The guard of the agent's command entries: the settle time after a list comes, and the press's own values
 * at its release. The clock is the page's own (`performance.now()`), set by the case.
 */

import { renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { SETTLE_MS } from '../../src/mobile/session/settle'
import { useEntryPress } from '../../src/mobile/session/useEntryPress'

afterEach(() => {
  vi.restoreAllMocks()
})

/** The entry button of a command, as the list draws it. */
function entry(name: string | null): HTMLElement {
  const button = document.createElement('button')
  if (name !== null) button.dataset['command'] = name
  return button
}

/** The guard over a list that came at `cameAt` on the clock. */
function guardOver(cameAt: number, first: { names: readonly string[]; live: boolean } = { names: ['compact', 'review'], live: true }) {
  vi.spyOn(performance, 'now').mockReturnValue(cameAt)
  return renderHook((props: { names: readonly string[]; live: boolean }) => useEntryPress(props), {
    initialProps: first
  })
}

describe('the press guard of the command entries', () => {
  it('takes no press that begins within the settle time after the list came, and one that begins at its end', () => {
    const { result } = guardOver(5_000)
    const button = entry('compact')
    expect(result.current.begin(button, 5_000 + SETTLE_MS - 1), 'a press one millisecond inside the settle time').toBeNull()
    expect(result.current.begin(button, 5_000 + SETTLE_MS), 'a press at the end of the settle time').not.toBeNull()
  })

  it('takes no press on a control that is not an entry of the list', () => {
    const { result } = guardOver(5_000)
    expect(result.current.begin(entry(null), 9_000), 'a control with no command').toBeNull()
    expect(result.current.begin(entry('model'), 9_000), 'a command that the list does not hold').toBeNull()
  })

  it('commits a press that began on an entry and is released on it with the list as it was', () => {
    const { result } = guardOver(5_000)
    const button = entry('review')
    const kept = result.current.begin(button, 9_000)
    expect(kept).not.toBeNull()
    expect(result.current.end(button, kept ?? {})).toBe(true)
  })

  it('commits nothing where the entries were not live between the begin and the release', () => {
    const { result, rerender } = guardOver(5_000)
    const button = entry('review')
    const kept = result.current.begin(button, 9_000) ?? {}
    rerender({ names: ['compact', 'review'], live: false })
    rerender({ names: ['compact', 'review'], live: true })
    expect(result.current.end(button, kept), 'a press that met a moment of the list not live').toBe(false)
  })

  it('commits nothing where the pressed entry left the list before the release', () => {
    const { result, rerender } = guardOver(5_000)
    const button = entry('review')
    const kept = result.current.begin(button, 9_000) ?? {}
    rerender({ names: ['compact'], live: true })
    expect(result.current.end(button, kept), 'a press whose entry is gone').toBe(false)
  })

  it('commits nothing where the list is not live when the press begins', () => {
    const { result } = guardOver(5_000, { names: ['compact'], live: false })
    expect(result.current.begin(entry('compact'), 9_000)).toBeNull()
  })
})
