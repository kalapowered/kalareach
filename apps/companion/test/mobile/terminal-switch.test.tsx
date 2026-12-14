import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { BackStackProvider } from '../../src/components/back-stack'
import { fakeHost } from '../../src/host/fake'
import { NO_LATCH } from '../../src/mobile/model/accessory'
import { TerminalDock, type ControlSwitch } from '../../src/mobile/session/TerminalDock'

afterEach(cleanup)

function dock(active = false) {
  const { port } = fakeHost()
  const onTake = vi.fn()
  const onRelease = vi.fn()
  const onKey = vi.fn()
  const current = { session: 'a', take: 1 }
  const draw = (change: Partial<ControlSwitch> = {}) => (
    <BackStackProvider source={port}>
      <TerminalDock
        surface="ios"
        latch={NO_LATCH}
        keysOff={false}
        origin={() => ({ ...current })}
        onKey={onKey}
        control={{
          id: 'control',
          held: true,
          asking: false,
          disabled: false,
          reason: null,
          reasonId: 'why',
          onTake,
          onRelease,
          ...change
        }}
        stop={null}
        trayId="tray"
        trayOpener={null}
        onTray={() => undefined}
        tray={null}
      />
    </BackStackProvider>
  )
  const rendered = render(draw())
  const button = screen.getByRole('switch', { name: 'Take control' })
  button.focus()
  // A DOM fixture has no touch highlight. Model its presence at the release.
  const matches = button.matches.bind(button)
  vi.spyOn(button, 'matches').mockImplementation((selector) => selector === ':active' ? active : matches(selector))
  return {
    button, current, onTake, onRelease, onKey,
    show: (change: Partial<ControlSwitch>) => { rendered.rerender(draw(change)) },
    unmount: rendered.unmount
  }
}

const space = { key: ' ', code: 'Space' }

describe('Space on the terminal control switch', () => {
  it('finishes one plain press when the browser has already cleared the active state', () => {
    const { button, onTake, onRelease, onKey } = dock()
    fireEvent.keyDown(button, space)
    fireEvent.keyDown(button, { ...space, repeat: true })
    expect(onRelease).not.toHaveBeenCalled()
    expect(button.matches(':active')).toBe(false)
    expect(fireEvent.keyUp(button, space)).toBe(false)
    fireEvent.keyUp(button, space)
    expect(onRelease).toHaveBeenCalledTimes(1)
    expect(onTake).not.toHaveBeenCalled()
    expect(onKey).not.toHaveBeenCalled()
  })

  it('leaves a still-active button to the browser for a single native click', () => {
    const { button, onRelease } = dock(true)
    fireEvent.keyDown(button, space)
    expect(fireEvent.keyUp(button, space)).toBe(true)
    expect(onRelease).not.toHaveBeenCalled()
    fireEvent.click(button, { detail: 0 })
    expect(onRelease).toHaveBeenCalledTimes(1)
  })

  for (const edge of ['keydown', 'keyup']) {
    for (const active of [false, true]) {
      it(`respects a cancelled ${edge} and recovers on the next press, active ${String(active)}`, () => {
        const { button, onRelease } = dock(active)
        button.addEventListener(edge, (event) => event.preventDefault(), { once: true })
        fireEvent.keyDown(button, space)
        expect(fireEvent.keyUp(button, space)).toBe(false)
        expect(onRelease).not.toHaveBeenCalled()
        fireEvent.keyDown(button, space)
        const native = fireEvent.keyUp(button, space)
        expect(native).toBe(active)
        if (native) fireEvent.click(button, { detail: 0 })
        expect(onRelease).toHaveBeenCalledTimes(1)
      })
    }
  }

  it('keeps Enter and a click without a pointer on the native click path', () => {
    const { button, onRelease } = dock()
    expect(fireEvent.keyDown(button, { key: 'Enter' })).toBe(true)
    fireEvent.click(button, { detail: 0 })
    fireEvent.keyUp(button, { key: 'Enter' })
    expect(onRelease).toHaveBeenCalledTimes(1)
    fireEvent.keyDown(button, space)
    fireEvent.click(button, { detail: 0 })
    fireEvent.keyUp(button, space)
    expect(onRelease).toHaveBeenCalledTimes(2)
  })

  for (const extra of [
    { ctrlKey: true }, { altKey: true }, { metaKey: true }, { shiftKey: true },
    { isComposing: true }, { keyCode: 229 }
  ]) {
    it(`does not toggle with ${JSON.stringify(extra)} on either edge`, () => {
      const { button, onRelease } = dock()
      fireEvent.keyDown(button, { ...space, ...extra })
      fireEvent.keyUp(button, space)
      fireEvent.keyDown(button, space)
      fireEvent.keyUp(button, { ...space, ...extra })
      expect(onRelease).not.toHaveBeenCalled()
    })
  }

  it('discards a lost press on blur, a pointer, composition or a hidden page', () => {
    const { button, onRelease } = dock()
    for (const interrupt of [
      () => {
        button.blur()
        button.focus()
      },
      () => fireEvent.blur(window),
      () => fireEvent.pointerDown(document.body),
      () => fireEvent.compositionStart(button),
      () => fireEvent(document, new Event('visibilitychange'))
    ]) {
      fireEvent.keyDown(button, space)
      interrupt()
      fireEvent.keyDown(button, { ...space, repeat: true })
      fireEvent.keyUp(button, space)
    }
    expect(onRelease).not.toHaveBeenCalled()
  })

  it('cannot transfer a held key to another take, session, state or mount', () => {
    const { button, current, onRelease, onTake, show, unmount } = dock()
    for (const change of [{ disabled: true }, { held: false }, { asking: true, held: false }]) {
      fireEvent.keyDown(button, space)
      show(change)
      show({})
      button.focus()
      fireEvent.keyUp(button, space)
    }
    fireEvent.keyDown(button, space)
    current.take += 1
    fireEvent.keyUp(button, space)
    fireEvent.keyDown(button, space)
    current.session = 'b'
    fireEvent.keyUp(button, space)
    fireEvent.keyDown(button, space)
    unmount()
    const next = dock()
    fireEvent.keyUp(next.button, space)
    expect(next.onRelease).not.toHaveBeenCalled()
    expect(onRelease).not.toHaveBeenCalled()
    expect(onTake).not.toHaveBeenCalled()
  })
})
