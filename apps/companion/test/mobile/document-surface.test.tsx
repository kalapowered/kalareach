import { StrictMode } from 'react'
import { act, cleanup, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'

import { AppProvider } from '../../src/app/state'
import { fakeHost } from '../../src/host/fake'
import { Shell } from '../../src/mobile/entry'
import { VoiceRoute } from '../../src/voice/VoiceRoute'

afterEach(() => {
  cleanup()
  vi.restoreAllMocks()
  delete document.documentElement.dataset.surface
})

describe('the surface for the phone bars', () => {
  for (const surface of ['ios', 'android'] as const) {
    it('sets ' + surface + ' before either bar measures its first height', async () => {
      const { port } = fakeHost()
      const heights: { bar: string; surface: string | undefined }[] = []
      const height = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight')
      if (height?.get === undefined) throw new Error('missing height getter')
      vi.spyOn(HTMLElement.prototype, 'offsetHeight', 'get').mockImplementation(function (this: HTMLElement) {
        if (this.matches('.m-tabbar, .m-topbar')) {
          heights.push({ bar: this.matches('.m-tabbar') ? 'tabs' : 'title', surface: document.documentElement.dataset.surface })
        }
        return Number(height.get?.call(this))
      })
      const view = render(
        <StrictMode>
          <AppProvider port={port}>
            <Shell surface={surface} firstRun={false} />
          </AppProvider>
        </StrictMode>
      )
      await screen.findByRole('navigation', { name: 'Sections' })
      expect(new Set(heights.map((item) => item.bar))).toEqual(new Set(['tabs', 'title']))
      expect(heights.filter((item) => item.surface !== surface)).toEqual([])
      view.unmount()
      expect(document.documentElement.dataset.surface).toBeUndefined()
    })
  }

  it('keeps the phone surface through first launch and restores the enclosing document', async () => {
    const { port, controls } = fakeHost()
    document.documentElement.dataset.surface = 'desktop'
    controls.setPairing({ hosts: [{
      reference: 'studio-reference', name: 'studio', in_use: true, in_contact: true, mark: '3fa9-1c07-b2e4-77ab',
      owner: false, authority: 'answer questions', grant_expires_at_ms: null
    }] })
    const view = render(<AppProvider port={port}><Shell surface="android" /></AppProvider>)
    await screen.findByRole('navigation', { name: 'Sections' })
    expect(document.documentElement.dataset.surface).toBe('android')
    act(() => { controls.setPairing({ hosts: [] }) })
    await screen.findByRole('heading', { name: 'Pair your computer' })
    expect(document.documentElement.dataset.surface).toBe('android')
    view.unmount()
    expect(document.documentElement.dataset.surface).toBe('desktop')
  })

  it('an embedded view does not restore a phone surface when its shell leaves', () => {
    const { port } = fakeHost()
    const view = render(
      <AppProvider port={port}>
        <Shell surface="ios" firstRun={false} />
        <VoiceRoute surface="ios" embedded />
      </AppProvider>
    )
    expect(document.documentElement.dataset.surface).toBe('ios')
    view.unmount()
    expect(document.documentElement.dataset.surface).toBeUndefined()
  })
})
