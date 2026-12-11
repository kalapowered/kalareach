/**
 * The phone's Back as one stack of open surfaces: which surface a Back closes, in what order, and what
 * an empty stack does.
 */

import { act, cleanup, render } from '@testing-library/react'
import { StrictMode, useState, type ReactNode } from 'react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import {
  BACK_LAYER,
  BackStackProvider,
  useBackItem,
  type BackSource
} from '../../src/components/back-stack'
import { fakeHost } from '../../src/host/fake'
import { Shell } from '../../src/mobile/entry'

afterEach(cleanup)

/** A source of Backs that a case can fire, and a count of the times the application was asked to leave. */
function backs() {
  const listeners = new Set<() => void>()
  const leaves = { count: 0 }
  const source: BackSource = {
    onPlatformBack: (listener) => {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    },
    leaveApp: () => {
      leaves.count += 1
      return Promise.resolve()
    }
  }
  const press = (times = 1): void => {
    act(() => {
      for (let i = 0; i < times; i += 1) for (const listener of [...listeners]) listener()
    })
  }
  return { source, leaves, press, listening: () => listeners.size }
}

function Item({
  layer,
  name,
  calls,
  active = true,
  screen
}: {
  layer: number
  name: string
  calls: string[]
  active?: boolean
  screen?: string
}): ReactNode {
  useBackItem(
    layer,
    active,
    () => {
      calls.push(name)
    },
    screen
  )
  return null
}

/**
 * A surface that each Back moves on to the next of `steps`, under the name of the step it shows, and
 * that leaves the stack after the last: the shell going from the account page to the session it was
 * opened over, and from the session to the list.
 */
function Walker({ steps, calls }: { steps: readonly string[]; calls: string[] }): ReactNode {
  const [at, setAt] = useState(0)
  useBackItem(
    BACK_LAYER.place,
    at < steps.length,
    () => {
      calls.push(steps[at] ?? '')
      setAt(at + 1)
    },
    steps[at]
  )
  return null
}

describe('the stack of open surfaces', () => {
  it('asks the application to leave once, and closes nothing, where no surface is open', () => {
    const { source, leaves, press } = backs()
    const calls: string[] = []
    render(
      <BackStackProvider source={source}>
        <Item layer={BACK_LAYER.place} name="place" calls={calls} active={false} />
      </BackStackProvider>
    )
    press()
    expect(leaves.count).toBe(1)
    expect(calls).toEqual([])
  })

  it('closes only the surface on top, by layer, and not the one that registered last', () => {
    const { source, leaves, press } = backs()
    const calls: string[] = []
    render(
      <BackStackProvider source={source}>
        <Item layer={BACK_LAYER.place} name="place" calls={calls} />
        <Item layer={BACK_LAYER.settings} name="settings" calls={calls} />
        <Item layer={BACK_LAYER.sheet} name="sheet" calls={calls} />
      </BackStackProvider>
    )
    press()
    expect(calls).toEqual(['settings'])
    expect(leaves.count).toBe(0)
  })

  it('takes two Backs that come before the screen changes to two surfaces, each once', () => {
    const { source, leaves, press } = backs()
    const calls: string[] = []
    render(
      <BackStackProvider source={source}>
        <Item layer={BACK_LAYER.place} name="place" calls={calls} />
        <Item layer={BACK_LAYER.sheet} name="sheet" calls={calls} />
      </BackStackProvider>
    )
    press(2)
    expect(calls).toEqual(['sheet', 'place'])
    expect(leaves.count).toBe(0)
  })

  it('commits the change of a Back before the next one is read, so two Backs at once never leave over an open surface', () => {
    const { source, leaves, press } = backs()
    const calls: string[] = []
    render(
      <BackStackProvider source={source}>
        <Walker steps={['account', 'session']} calls={calls} />
      </BackStackProvider>
    )
    // Two Backs with no commit of the page between them: the first moves the surface on, the second
    // closes it where it now stands, and neither leaves the application.
    press(2)
    expect(calls).toEqual(['account', 'session'])
    expect(leaves.count).toBe(0)
    press()
    expect(leaves.count).toBe(1)
    expect(calls).toEqual(['account', 'session'])
  })

  it('asks a surface again once it shows another screen, and passes it while its screen is the same', () => {
    const { source, leaves, press } = backs()
    const calls: string[] = []
    const tree = (screen: string): ReactNode => (
      <BackStackProvider source={source}>
        <Item layer={BACK_LAYER.place} name="place" calls={calls} screen={screen} />
      </BackStackProvider>
    )
    // The Back moves the surface to another screen, and it stays in the stack: the next Back is for it.
    const { rerender } = render(tree('account'))
    press()
    rerender(tree('session'))
    press()
    expect(calls).toEqual(['place', 'place'])
    expect(leaves.count).toBe(0)
    // A Back that changed nothing is spent: the next one goes past the surface, and here leaves.
    press()
    expect(calls).toEqual(['place', 'place'])
    expect(leaves.count).toBe(1)
  })

  it('leaves once, after the surfaces are gone, and not while one is open', () => {
    const { source, leaves, press } = backs()
    const calls: string[] = []
    const tree = (open: boolean): ReactNode => (
      <BackStackProvider source={source}>
        <Item layer={BACK_LAYER.sheet} name="sheet" calls={calls} active={open} />
      </BackStackProvider>
    )
    const { rerender } = render(tree(true))
    press()
    expect(leaves.count).toBe(0)
    rerender(tree(false))
    press()
    expect(leaves.count).toBe(1)
    expect(calls).toEqual(['sheet'])
  })

  it('registers one item and one listener under the development double effect, and keeps none after it unmounts', () => {
    const { source, press, listening } = backs()
    const calls: string[] = []
    const { unmount } = render(
      <StrictMode>
        <BackStackProvider source={source}>
          <Item layer={BACK_LAYER.sheet} name="sheet" calls={calls} />
        </BackStackProvider>
      </StrictMode>
    )
    expect(listening()).toBe(1)
    press()
    expect(calls).toEqual(['sheet'])
    unmount()
    expect(listening()).toBe(0)
  })

  it('subscribes to the port’s Back on a phone and not at all on the desktop, whose shell has no stack', () => {
    for (const [surface, listens] of [
      ['desktop', false],
      ['ios', true],
      ['android', true]
    ] as const) {
      const { port } = fakeHost()
      // The port counts those who ask it for the Back.
      const subscription = vi.spyOn(port, 'onPlatformBack')
      const { unmount } = render(
        <AppProvider port={port}>
          <Shell surface={surface} firstRun={false} />
        </AppProvider>
      )
      if (listens) expect(subscription, surface).toHaveBeenCalled()
      else expect(subscription, surface).not.toHaveBeenCalled()
      unmount()
    }
  })

  it('stands in no stack, and breaks nothing, where a surface renders with no stack around it', () => {
    const calls: string[] = []
    expect(() => render(<Item layer={BACK_LAYER.sheet} name="sheet" calls={calls} />)).not.toThrow()
    expect(calls).toEqual([])
  })
})
