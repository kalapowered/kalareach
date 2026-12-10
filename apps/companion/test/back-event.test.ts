/**
 * The platform's Back as the framework gives it to the page: asked for once for each page load, on
 * Android only, and never taken back.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'

const asked = vi.hoisted(() =>
  vi.fn<(callback: () => void) => Promise<{ readonly unregister: () => Promise<void> }>>()
)
vi.mock('@tauri-apps/api/app', () => ({ onBackButtonPress: asked }))

const ANDROID = 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/126.0 Mobile Safari/537.36'
const IPHONE = 'Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Mobile/15E148'
const DESKTOP = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/126.0 Safari/537.36'

afterEach(() => {
  vi.restoreAllMocks()
  asked.mockReset()
})

/** A fresh copy of the module, which holds the one request of a page load, on a device with this agent. */
async function pageLoad(agent: string): Promise<typeof import('../src/host/back-event')> {
  vi.resetModules()
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue(agent)
  return import('../src/host/back-event')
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
    const { startBackEvent, subscribeBack } = await pageLoad(ANDROID)
    startBackEvent()
    startBackEvent()
    const heard = vi.fn()
    const stop = subscribeBack(heard)
    stop()
    subscribeBack(heard)
    await Promise.resolve()
    expect(asked).toHaveBeenCalledTimes(1)
    expect(unregister).not.toHaveBeenCalled()
  })

  it('reaches each listener that stands at the Back, and none that has stopped', async () => {
    asked.mockResolvedValue({ unregister: () => Promise.resolve() })
    const { startBackEvent, subscribeBack } = await pageLoad(ANDROID)
    startBackEvent()
    const first = vi.fn()
    const second = vi.fn()
    subscribeBack(first)
    const stop = subscribeBack(second)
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
    const { startBackEvent, subscribeBack } = await pageLoad(ANDROID)
    startBackEvent()
    const heard = vi.fn()
    subscribeBack(heard)
    frameworkBack()()
    answer({ unregister: () => Promise.resolve() })
    await Promise.resolve()
    expect(heard).toHaveBeenCalledTimes(1)
    expect(asked).toHaveBeenCalledTimes(1)
  })

  it('is asked for on an iPhone and on a computer no time at all', async () => {
    for (const agent of [IPHONE, DESKTOP]) {
      asked.mockClear()
      const { startBackEvent } = await pageLoad(agent)
      startBackEvent()
      expect(asked, agent).not.toHaveBeenCalled()
    }
  })

  it('logs a request that fails once, asks no more, and still reaches the listeners', async () => {
    const logged = vi.spyOn(console, 'error').mockImplementation(() => undefined)
    asked.mockRejectedValue(new Error('no listener may be registered'))
    const { startBackEvent, subscribeBack } = await pageLoad(ANDROID)
    startBackEvent()
    startBackEvent()
    await vi.waitFor(() => {
      expect(logged).toHaveBeenCalledTimes(1)
    })
    expect(asked).toHaveBeenCalledTimes(1)
    const heard = vi.fn()
    subscribeBack(heard)
    frameworkBack()()
    expect(heard).toHaveBeenCalledTimes(1)
  })
})
