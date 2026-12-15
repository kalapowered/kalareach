/**
 * The phone's shell follows the visual viewport.
 *
 * A software keyboard shrinks the visual viewport and leaves the layout viewport its height. Where
 * the platform then pans the page to keep a focused field in sight, the visual viewport is
 * scrolled down inside the layout viewport by `offsetTop`, and the top of the shell is above what
 * the person sees. The shell goes with the visual viewport by that much, and what the keyboard
 * takes is what the visual viewport lost, panned or not.
 */

import { afterEach, describe, expect, it } from 'vitest'
import { act, cleanup, render } from '@testing-library/react'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { MobileApp } from '../../src/mobile/MobileApp'
import { useKeyboardInset } from '../../src/mobile/useLifecycle'

/** A visual viewport a test moves, as a platform does. */
class FakeViewport extends EventTarget {
  height = 844
  offsetTop = 0
  scale = 1

  move(height: number, offsetTop: number): void {
    this.height = height
    this.offsetTop = offsetTop
    this.dispatchEvent(new Event('resize'))
    this.dispatchEvent(new Event('scroll'))
  }
}

function Probe(): null {
  useKeyboardInset()
  return null
}

const root = document.documentElement
const measured = () => ({
  keyboard: root.style.getPropertyValue('--keyboard'),
  pan: root.style.getPropertyValue('--pan'),
  visible: root.style.getPropertyValue('--visible-height')
})

describe('the shell and the visual viewport', () => {
  afterEach(() => {
    cleanup()
    Reflect.deleteProperty(window, 'visualViewport')
  })

  function withViewport(): FakeViewport {
    const viewport = new FakeViewport()
    Object.defineProperty(window, 'visualViewport', { configurable: true, value: viewport })
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 844 })
    return viewport
  }

  it('says what the keyboard takes, with the page where it was', () => {
    const viewport = withViewport()
    render(<Probe />)
    expect(measured()).toEqual({ keyboard: '0px', pan: '0px', visible: '844px' })
    act(() => {
      viewport.move(500, 0)
    })
    expect(measured()).toEqual({ keyboard: '344px', pan: '0px', visible: '500px' })
    act(() => {
      viewport.move(844, 0)
    })
    expect(measured()).toEqual({ keyboard: '0px', pan: '0px', visible: '844px' })
  })

  it('says what the keyboard takes and how far the page was panned, when the platform pans it for a field', () => {
    const viewport = withViewport()
    render(<Probe />)
    // The visual viewport lost the keyboard's 344 px, and the platform scrolled it all the way down
    // in the layout viewport: the bottom of the layout viewport is above the keyboard, and the top
    // 344 px of the shell are above the screen.
    act(() => {
      viewport.move(500, 344)
    })
    expect(measured()).toEqual({ keyboard: '344px', pan: '344px', visible: '500px' })
    // Partway: the shell follows by as much as the viewport moved.
    act(() => {
      viewport.move(500, 120)
    })
    expect(measured()).toEqual({ keyboard: '344px', pan: '120px', visible: '500px' })
  })

  it('says the same when the platform shrinks the layout viewport to what is visible while it pans', () => {
    const viewport = withViewport()
    render(<Probe />)
    // The layout viewport is now the 362 px that are visible, scrolled 337 px down: the page has
    // the height it had without a keyboard, 699 px, and the keyboard took the difference.
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 362 })
    act(() => {
      viewport.move(362, 337)
    })
    expect(measured()).toEqual({ keyboard: '337px', pan: '337px', visible: '362px' })
  })

  function phone(surface: 'ios' | 'android'): HTMLElement {
    const { port } = fakeHost()
    const { container } = render(
      <AppProvider port={port}>
        <MobileApp surface={surface} storage={null} />
      </AppProvider>
    )
    const shell = container.querySelector<HTMLElement>('.m-shell')
    if (shell === null) throw new Error('missing phone shell')
    return shell
  }

  it('keeps the keyboard inset when iOS pans only part of the way and shrinks innerHeight', () => {
    const viewport = withViewport()
    const shell = phone('ios')
    let height = 874
    Object.defineProperty(shell, 'clientHeight', { get: () => height })
    for (const pan of [403, 393, 338, 395, 403]) {
      Object.defineProperty(window, 'innerHeight', { configurable: true, value: height - pan })
      act(() => viewport.move(471, pan))
      expect(measured()).toEqual({ keyboard: '403px', pan: `${String(pan)}px`, visible: '471px' })
    }
    // A rotation gives the shell a different height during the same visit.
    height = 402
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 334 })
    act(() => viewport.move(220, 68))
    expect(measured()).toEqual({ keyboard: '182px', pan: '68px', visible: '220px' })
  })

  it('ignores the shell during a pinch or an unpanned resize', () => {
    const viewport = withViewport()
    const shell = phone('ios')
    Object.defineProperty(shell, 'clientHeight', { value: 874 })
    viewport.scale = 2
    act(() => viewport.move(437, 120))
    expect(measured()).toEqual({ keyboard: '0px', pan: '0px', visible: '' })
    viewport.scale = 1
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 471 })
    act(() => viewport.move(471, 0))
    expect(measured()).toEqual({ keyboard: '0px', pan: '0px', visible: '471px' })
  })

  it('does not count space the Android keyboard has already taken', () => {
    const viewport = withViewport()
    const shell = phone('android')
    Object.defineProperty(shell, 'clientHeight', { value: 874 })
    Object.defineProperty(window, 'innerHeight', { configurable: true, value: 471 })
    root.setAttribute('data-native-ime', '')
    try {
      act(() => viewport.move(471, 0))
      expect(measured()).toEqual({ keyboard: '0px', pan: '0px', visible: '471px' })
    } finally {
      root.removeAttribute('data-native-ime')
    }
  })

  it('takes a pinch zoom for neither a keyboard nor a pan', () => {
    const viewport = withViewport()
    render(<Probe />)
    // A person zoomed in and scrolled down: the visual viewport is smaller and further down inside
    // the layout viewport, which is the zoom's doing and not a keyboard's or the platform's pan, so
    // the shell stays where it is and the whole of it can still be reached.
    viewport.scale = 2
    act(() => {
      viewport.move(422, 300)
    })
    expect(measured()).toEqual({ keyboard: '0px', pan: '0px', visible: '' })
    // Zoomed out again, a keyboard is measured as it was.
    viewport.scale = 1
    act(() => {
      viewport.move(500, 0)
    })
    expect(measured()).toEqual({ keyboard: '344px', pan: '0px', visible: '500px' })
  })

  it('clears every viewport measurement when the shell goes', () => {
    const viewport = withViewport()
    const { unmount } = render(<Probe />)
    act(() => {
      viewport.move(500, 344)
    })
    unmount()
    expect(measured()).toEqual({ keyboard: '', pan: '', visible: '' })
  })
})
