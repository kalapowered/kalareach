/**
 * The platform's Back as the framework gives it to the page: asked for once for each page load, when
 * the host port is built, on Android only, and never taken back.
 *
 * A limit of the framework, which no case here can change: after a reload it keeps the channel of the
 * old page, and until the new page's request is taken a Back can end in that dead channel and do
 * nothing. A request that fails leaves the page with no event: on a first load the framework's own
 * Back then acts, and after a reload a Back does nothing. The cases hold what the page does: it asks
 * again at each load, and asks no more after a failure.
 *
 * A case that needs the framework's call of the function that the page gave it makes that call by
 * hand, as the framework does at a Back: after the request was answered in most cases, and before it
 * in one. The failure case calls nothing, since a refused request is never answered.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'

import type { HostPort } from '../src/host/port'

const asked = vi.hoisted(() =>
  vi.fn<(callback: () => void) => Promise<{ readonly unregister: () => Promise<void> }>>()
)
vi.mock('@tauri-apps/api/app', () => ({ onBackButtonPress: asked }))
// The port is built whole, so the rest of the bridge answers with nothing.
vi.mock('@tauri-apps/api/core', () => ({
  invoke: () => Promise.resolve(null),
  Channel: class {
    onmessage: (message: unknown) => void = () => undefined
  }
}))
vi.mock('@tauri-apps/api/event', () => ({
  listen: () => Promise.resolve(() => undefined)
}))

const ANDROID = 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/126.0 Mobile Safari/537.36'
const IPHONE = 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148'
const DESKTOP = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/126.0 Safari/537.36'

afterEach(() => {
  vi.restoreAllMocks()
  asked.mockReset()
})

/**
 * A fresh copy of the port module, which holds the one request of a page load, on a device with this
 * agent. `build` builds a port of that page load, as the page does when it starts.
 */
async function pageLoad(agent: string): Promise<{ readonly build: () => HostPort }> {
  vi.resetModules()
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue(agent)
  const { tauriPort } = await import('../src/host/tauri')
  return { build: tauriPort }
}

/** The function that the framework calls at each Back: the one the module gave to the request. */
function frameworkBack(): () => void {
  const callback = asked.mock.calls[0]?.[0]
  if (callback === undefined) throw new Error('the Back event was not asked for')
  return callback
}

describe('the Back event of the framework', () => {
  it('is asked for once on Android, however often the page asks, and never taken back', async () => {
    const unregister = vi.fn(() => Promise.resolve())
    asked.mockResolvedValue({ unregister })
    const { build } = await pageLoad(ANDROID)
    build()
    build()
    const heard = vi.fn()
    const stop = build().onPlatformBack(heard)
    stop()
    build().onPlatformBack(heard)
    await Promise.resolve()
    expect(asked).toHaveBeenCalledTimes(1)
    expect(unregister).not.toHaveBeenCalled()
  })

  it('reaches each listener that stands at the Back, and none that has stopped', async () => {
    asked.mockResolvedValue({ unregister: () => Promise.resolve() })
    const { build } = await pageLoad(ANDROID)
    const port = build()
    const first = vi.fn()
    const second = vi.fn()
    port.onPlatformBack(first)
    const stop = port.onPlatformBack(second)
    frameworkBack()()
    expect(first).toHaveBeenCalledTimes(1)
    expect(second).toHaveBeenCalledTimes(1)
    stop()
    frameworkBack()()
    expect(first).toHaveBeenCalledTimes(2)
    expect(second).toHaveBeenCalledTimes(1)
  })

  it('reaches a listener that came after the request, and is not lost to one that is still unanswered', async () => {
    let answer: (listener: { readonly unregister: () => Promise<void> }) => void = () => undefined
    asked.mockReturnValue(
      new Promise((resolve) => {
        answer = resolve
      })
    )
    const { build } = await pageLoad(ANDROID)
    const port = build()
    const heard = vi.fn()
    port.onPlatformBack(heard)
    frameworkBack()()
    answer({ unregister: () => Promise.resolve() })
    await Promise.resolve()
    expect(heard).toHaveBeenCalledTimes(1)
    expect(asked).toHaveBeenCalledTimes(1)
  })

  it('is asked for on an iPhone and on a computer no time at all', async () => {
    for (const agent of [IPHONE, DESKTOP]) {
      asked.mockClear()
      const { build } = await pageLoad(agent)
      build()
      expect(asked, agent).not.toHaveBeenCalled()
    }
  })

  it('is asked for again by each page load, and the request of an earlier load is not taken back', async () => {
    const unregister = vi.fn(() => Promise.resolve())
    asked.mockResolvedValue({ unregister })
    const first = await pageLoad(ANDROID)
    first.build()
    const second = await pageLoad(ANDROID)
    second.build()
    await Promise.resolve()
    expect(asked).toHaveBeenCalledTimes(2)
    expect(unregister).not.toHaveBeenCalled()
  })

  // The framework refused the request, so it never calls the function that the module gave it: the
  // page gets no Back event, and a failed request is not asked again. On a first load the framework's
  // own Back then acts; after a reload the old page's channel is the only one, and a Back does nothing.
  it('logs a request that fails once and asks no more, so that the page gets no Back from the framework', async () => {
    const logged = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    asked.mockRejectedValue(new Error('no listener may be registered'))
    const { build } = await pageLoad(ANDROID)
    build()
    build()
    await vi.waitFor(() => {
      expect(logged).toHaveBeenCalledTimes(1)
    })
    const stop = build().onPlatformBack(vi.fn())
    stop()
    build().onPlatformBack(vi.fn())
    await Promise.resolve()
    expect(asked).toHaveBeenCalledTimes(1)
    expect(logged).toHaveBeenCalledTimes(1)
  })
})
