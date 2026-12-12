import { afterEach, describe, expect, it, vi } from 'vitest'

import type { HostPort } from '../src/host/port'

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
  vi.useRealTimers()
  vi.unstubAllGlobals()
  vi.restoreAllMocks()
})

async function page(agent = ANDROID): Promise<() => HostPort> {
  vi.resetModules()
  vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue(agent)
  return (await import('../src/host/tauri')).tauriPort
}

function bridge() {
  const channel = {
    postMessage: vi.fn<(word: string) => void>(),
    onmessage: null as ((event: { data: unknown }) => void) | null
  }
  vi.stubGlobal('krBackState', channel)
  return {
    channel,
    post: channel.postMessage,
    send: (data: unknown) => { channel.onmessage?.({ data }) }
  }
}

describe('Android Back', () => {
  it('waits for the stack before it answers a probe', async () => {
    const { post, send } = bridge()
    const build = await page()
    build()
    build()
    send('probe')
    send('check')
    send('back')
    expect(post.mock.calls).toEqual([['opening']])
    const receive = vi.fn()
    build().onPlatformBack(receive)
    expect(post.mock.calls).toEqual([['opening']])
    await Promise.resolve()
    send('check')
    expect(post.mock.calls).toEqual([['opening'], ['ready'], ['present']])
    expect(receive).not.toHaveBeenCalled()
    send('back')
    expect(receive).toHaveBeenCalledTimes(1)
  })

  it('delivers to the current stack only, even if the old stack stops late', async () => {
    const { send } = bridge()
    const port = (await page())()
    const first = vi.fn()
    const stop = port.onPlatformBack(first)
    const current = vi.fn()
    port.onPlatformBack(current)
    stop()
    send('back')
    send('probe')
    send('ready')
    send({ data: 'back' })
    send('back ')
    send('back')
    expect(first).not.toHaveBeenCalled()
    expect(current).toHaveBeenCalledTimes(1)
  })

  it('waits for a replacement stack before it confirms a press', async () => {
    const { send, post } = bridge()
    const port = (await page())()
    const stop = port.onPlatformBack(vi.fn())
    send('probe')
    stop()
    send('check')
    expect(post.mock.calls).toEqual([['opening'], ['ready']])
    const receive = vi.fn()
    port.onPlatformBack(receive)
    await Promise.resolve()
    send('back')
    expect(post.mock.calls).toEqual([['opening'], ['ready'], ['present']])
    expect(receive).toHaveBeenCalledTimes(1)
  })

  it('ignores a saved receiver after pagehide', async () => {
    const { channel, post, send } = bridge()
    const receive = vi.fn()
    const port = (await page())()
    port.onPlatformBack(receive)
    send('probe')
    const late = channel.onmessage
    window.dispatchEvent(new Event('pagehide'))
    expect(channel.onmessage).toBeNull()
    port.onPlatformBack(receive)
    late?.({ data: 'back' })
    late?.({ data: 'probe' })
    expect(receive).not.toHaveBeenCalled()
    expect(post.mock.calls).toEqual([['opening'], ['ready']])
  })

  it('retries a transient registration failure without another port', async () => {
    const { post, send } = bridge()
    const build = await page()
    vi.useFakeTimers()
    post.mockImplementationOnce(() => { throw new Error('not ready') })
    const receive = vi.fn()
    build().onPlatformBack(receive)
    vi.advanceTimersByTime(100)
    send('probe')
    send('back')
    expect(post.mock.calls).toEqual([['opening'], ['opening'], ['ready']])
    expect(receive).toHaveBeenCalledTimes(1)
  })

  it('bounds retries and cancels them on retirement', async () => {
    const { post } = bridge()
    const build = await page()
    vi.useFakeTimers()
    post.mockImplementation(() => { throw new Error('unavailable') })
    build()
    vi.advanceTimersByTime(500)
    expect(post).toHaveBeenCalledTimes(3)
    const next = await page()
    next()
    window.dispatchEvent(new Event('pagehide'))
    vi.advanceTimersByTime(500)
    expect(post).toHaveBeenCalledTimes(4)
  })

  it('leaves other platforms alone', async () => {
    const { post } = bridge()
    for (const agent of [IPHONE, DESKTOP]) (await page(agent))()
    expect(post).not.toHaveBeenCalled()
  })
})
