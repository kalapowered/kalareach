/**
 * A value that waits for the pointers to be released: one finger's release does not free it while
 * another is down, and the last release frees it once the tap that it makes has been handled.
 */

import { act, renderHook } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import { useAfterRelease } from '../../src/mobile/session/use-after-release'

function pointer(type: 'pointerdown' | 'pointerup' | 'pointercancel', pointerId: number): void {
  act(() => {
    window.dispatchEvent(new PointerEvent(type, { pointerId }))
  })
}

function tap(): void {
  act(() => {
    window.dispatchEvent(new MouseEvent('click'))
  })
}

function wait(ms: number): void {
  act(() => {
    vi.advanceTimersByTime(ms)
  })
}

function shown() {
  return renderHook(({ value }: { value: string }) => useAfterRelease(value)[0], { initialProps: { value: 'composer' } })
}

beforeEach(() => {
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

describe('a value that changes after the pointer is released', () => {
  it('shows a change at once while no pointer is down', () => {
    const hook = shown()
    hook.rerender({ value: 'program' })
    expect(hook.result.current).toBe('program')
  })

  it('keeps the value while a finger is down, and shows the latest one once the tap of its release is handled', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    hook.rerender({ value: 'program' })
    expect(hook.result.current, 'while the finger is down').toBe('composer')
    pointer('pointerup', 1)
    expect(hook.result.current, 'at the release, before the tap').toBe('composer')
    tap()
    expect(hook.result.current, 'while the tap is handled').toBe('composer')
    wait(1)
    expect(hook.result.current, 'after the tap').toBe('program')
  })

  it('keeps the value through the release of another finger, and frees it with the release of the last', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    pointer('pointerdown', 2)
    hook.rerender({ value: 'program' })
    pointer('pointerup', 2)
    tap()
    wait(1000)
    expect(hook.result.current, 'the first finger is still down').toBe('composer')
    pointer('pointerup', 1)
    tap()
    wait(1)
    expect(hook.result.current).toBe('program')
  })

  it('keeps the value through the cancel of another finger as through its release', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    pointer('pointerdown', 2)
    hook.rerender({ value: 'program' })
    pointer('pointercancel', 2)
    wait(1000)
    expect(hook.result.current).toBe('composer')
  })

  it('holds a change that comes after the release until the tap is handled', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    pointer('pointerup', 1)
    hook.rerender({ value: 'program' })
    expect(hook.result.current, 'the release waits for the tap that it makes').toBe('composer')
    tap()
    wait(1)
    expect(hook.result.current).toBe('program')
  })

  it('shows the value once a release that makes no tap has waited, and not before', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    hook.rerender({ value: 'program' })
    pointer('pointerup', 1)
    wait(299)
    expect(hook.result.current).toBe('composer')
    wait(1)
    expect(hook.result.current).toBe('program')
  })

  it('shows the value at once when the last pointer is cancelled, which makes no tap', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    hook.rerender({ value: 'program' })
    pointer('pointercancel', 1)
    expect(hook.result.current).toBe('program')
  })

  it('keeps holding when a finger comes down while the last release waits for its tap', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    hook.rerender({ value: 'program' })
    pointer('pointerup', 1)
    pointer('pointerdown', 2)
    wait(1000)
    expect(hook.result.current, 'the second finger is down').toBe('composer')
    pointer('pointerup', 2)
    tap()
    wait(1)
    expect(hook.result.current).toBe('program')
  })

  it('keeps a mouse release pending when another touchend was cancelled', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    hook.rerender({ value: 'program' })
    pointer('pointerup', 1)
    act(() => {
      const event = new Event('touchend', { bubbles: true, cancelable: true })
      event.preventDefault()
      document.body.dispatchEvent(event)
    })
    wait(1)
    expect(hook.result.current).toBe('composer')
    tap()
    wait(1)
    expect(hook.result.current).toBe('program')
  })

  it('keeps a drag without a click pending after an ordinary touchend', () => {
    const hook = shown()
    act(() => {
      window.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 2, pointerType: 'touch' }))
      window.dispatchEvent(new PointerEvent('pointermove', { pointerId: 2, pointerType: 'touch', clientY: 63 }))
    })
    hook.rerender({ value: 'program' })
    act(() => {
      window.dispatchEvent(new PointerEvent('pointerup', { pointerId: 2, pointerType: 'touch', clientY: 63 }))
      document.body.dispatchEvent(new Event('touchend', { bubbles: true, cancelable: true }))
    })
    wait(299)
    expect(hook.result.current).toBe('composer')
    wait(1)
    expect(hook.result.current).toBe('program')
  })

  it('does not move a control under another finger after a cancelled touchend', () => {
    const hook = shown()
    pointer('pointerdown', 1)
    pointer('pointerdown', 2)
    hook.rerender({ value: 'program' })
    pointer('pointerup', 2)
    act(() => {
      const event = new Event('touchend', { bubbles: true, cancelable: true })
      event.preventDefault()
      document.body.dispatchEvent(event)
    })
    wait(301)
    expect(hook.result.current).toBe('composer')
    pointer('pointercancel', 1)
    expect(hook.result.current).toBe('program')
  })

  it('finishes only the prevented tap of the released touch pointer', () => {
    const hook = renderHook(({ value }) => useAfterRelease(value), { initialProps: { value: 'composer' } })
    const touch = (type: string) => {
      act(() => {
        window.dispatchEvent(new PointerEvent(type, { pointerType: 'touch', pointerId: 12 }))
      })
    }
    const finish = (id: number) => {
      act(() => { hook.result.current[1](id) })
    }
    touch('pointerdown')
    hook.rerender({ value: 'program' })
    finish(12)
    expect(hook.result.current[0]).toBe('composer')
    touch('pointerup')
    finish(11)
    expect(hook.result.current[0]).toBe('composer')
    finish(12)
    expect(hook.result.current[0]).toBe('program')
    pointer('pointerdown', 12)
    hook.rerender({ value: 'composer' })
    pointer('pointerup', 12)
    finish(12)
    wait(299)
    expect(hook.result.current[0]).toBe('program')
    wait(1)
    expect(hook.result.current[0]).toBe('composer')
  })

  it('keeps a second press in place after the first touch loses its click', () => {
    const hook = renderHook(({ value }) => useAfterRelease(value), { initialProps: { value: 'composer' } })
    act(() => {
      for (const type of ['pointerdown', 'pointerup']) {
        window.dispatchEvent(new PointerEvent(type, { pointerType: 'touch', pointerId: 12 }))
      }
    })
    hook.rerender({ value: 'program' })
    pointer('pointerdown', 13)
    act(() => { hook.result.current[1](12) })
    wait(301)
    expect(hook.result.current[0]).toBe('composer')
    pointer('pointercancel', 13)
    expect(hook.result.current[0]).toBe('program')
  })
})
