/**
 * The platform's Back as the framework gives it to the page: asked for once for each page load, when
 * the host port is built, on Android only, and never taken back.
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
  window.dispatchEvent(new Event('pagehide'))
  vi.unstubAllGlobals()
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

  it('delivers to the current stack only, even if the old stack stops late', async () => {
    asked.mockResolvedValue({ unregister: () => Promise.resolve() })
    const { build } = await pageLoad(ANDROID)
    const port = build()
    const first = vi.fn()
    const second = vi.fn()
    const retire = port.onPlatformBack(first)
    const stop = port.onPlatformBack(second)
    retire()
    frameworkBack()()
    expect(first).not.toHaveBeenCalled()
    expect(second).toHaveBeenCalledTimes(1)
    stop()
    frameworkBack()()
    expect(second).toHaveBeenCalledTimes(1)
  })

  it('waits for both listeners and drains early Back presses once in order', async () => {
    const post = vi.fn()
    vi.stubGlobal('krBackState', { postMessage: post })
    asked.mockResolvedValue({ unregister: () => Promise.resolve() })
    const { build } = await pageLoad(ANDROID)
    const port = build()
    await Promise.resolve()
    expect(post.mock.calls).toEqual([['opening']])
    frameworkBack()()
    frameworkBack()()
    const stale = vi.fn()
    port.onPlatformBack(stale)()
    const actions = ['sheet', 'page', 'root']
    const closed: (string | undefined)[] = []
    port.onPlatformBack(() => { closed.push(actions.shift()) })
    expect(closed).toEqual([])
    frameworkBack()()
    await Promise.resolve()
    expect(stale).not.toHaveBeenCalled()
    expect(closed).toEqual(['sheet', 'page', 'root'])
    expect(post.mock.calls).toEqual([['opening'], ['ready']])
    window.dispatchEvent(new Event('pagehide'))
    frameworkBack()()
    await Promise.resolve()
    expect(post.mock.calls).toEqual([['opening'], ['ready'], ['gone']])
    expect(closed).toHaveLength(3)
  })

  it('bounds the queue and ignores stale registration after the page leaves', async () => {
    const post = vi.fn()
    vi.stubGlobal('krBackState', { postMessage: post })
    let finish: () => void = () => undefined
    asked.mockReturnValue(new Promise((resolve) => {
      finish = () => { resolve({ unregister: () => Promise.resolve() }) }
    }))
    const { build } = await pageLoad(ANDROID)
    const port = build()
    for (let i = 0; i < 20; i++) frameworkBack()()
    const heard = vi.fn()
    port.onPlatformBack(heard)
    await Promise.resolve()
    expect(heard).toHaveBeenCalledTimes(8)
    expect(post.mock.calls).toEqual([['opening']])
    window.dispatchEvent(new Event('pagehide'))
    finish()
    await Promise.resolve()
    expect(post.mock.calls).toEqual([['opening'], ['gone']])
  })

  it('ignores a late failure from a document that already left', async () => {
    const post = vi.fn()
    vi.stubGlobal('krBackState', { postMessage: post })
    let refuse: () => void = () => undefined
    asked.mockReturnValue(new Promise((_, reject) => {
      refuse = () => { reject(new Error('the old document was replaced')) }
    }))
    const { build } = await pageLoad(ANDROID)
    build().onPlatformBack(vi.fn())
    window.dispatchEvent(new Event('pagehide'))
    refuse()
    await Promise.resolve()
    expect(post.mock.calls).toEqual([['opening'], ['gone']])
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

  it('logs a request that fails once and asks no more, so that the page gets no Back from the framework', async () => {
    const post = vi.fn()
    vi.stubGlobal('krBackState', { postMessage: post })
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
    expect(post.mock.calls).toEqual([['opening'], ['failed']])
  })
})
