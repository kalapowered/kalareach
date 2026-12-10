/**
 * The remote images that the person asked for in a conversation: held for one opening, in the stream's memory
 * only, and every object URL given back when the stream goes or the opening changes.
 */

import { act, renderHook, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

import type { ImportedImage } from '../../src/host/port'
import { useImages } from '../../src/mobile/session/use-images'

const ADDRESS = 'https://a.test/x.png'
const OTHER = 'https://a.test/y.png'

function imported(url: string): ImportedImage {
  return { url, media_type: 'image/png', bytes: [137, 80, 78, 71] }
}

/** A stand-in for the host's import that answers at once, and counts what it was asked for. */
function porting(answer: (url: string) => Promise<ImportedImage> = (url) => Promise.resolve(imported(url))) {
  return { importRemoteImage: vi.fn(answer) }
}

/** A spy on the object URLs that the page makes. */
const spyOnCreate = () => vi.spyOn(URL, 'createObjectURL')

describe('the images of a conversation on the phone', () => {
  let made = 0
  let revoked: string[] = []
  let create: ReturnType<typeof spyOnCreate>

  beforeEach(() => {
    made = 0
    revoked = []
    create = spyOnCreate().mockImplementation(() => {
      made += 1
      return `blob:made-${String(made)}`
    })
    // The page's DOM has no object URLs of its own to give back: the case records what is given back.
    Object.defineProperty(URL, 'revokeObjectURL', {
      configurable: true,
      value: (url: string) => {
        revoked.push(url)
      }
    })
  })

  afterEach(() => {
    create.mockRestore()
    Reflect.deleteProperty(URL, 'revokeObjectURL')
  })

  it('imports nothing until the person asks, and then one image, by its address', async () => {
    const port = porting()
    const { result } = renderHook(() => useImages(port, 'first'))
    expect(port.importRemoteImage).not.toHaveBeenCalled()
    expect(result.current.urls.size).toBe(0)

    act(() => {
      result.current.importImage(ADDRESS)
    })
    await waitFor(() => {
      expect(result.current.urls.get(ADDRESS)).toBe('blob:made-1')
    })
    expect(port.importRemoteImage).toHaveBeenCalledTimes(1)
    expect(port.importRemoteImage).toHaveBeenCalledWith(ADDRESS)
    expect(result.current.urls.has(OTHER)).toBe(false)
  })

  it('asks the host once for an address whose import has not ended', async () => {
    const port = porting()
    const { result } = renderHook(() => useImages(port, 'first'))
    act(() => {
      result.current.importImage(ADDRESS)
      result.current.importImage(ADDRESS)
    })
    await waitFor(() => {
      expect(result.current.urls.size).toBe(1)
    })
    act(() => {
      result.current.importImage(ADDRESS)
    })
    expect(port.importRemoteImage).toHaveBeenCalledTimes(1)
  })

  it('revokes every object URL when the stream unmounts', async () => {
    const port = porting()
    const { result, unmount } = renderHook(() => useImages(port, 'first'))
    act(() => {
      result.current.importImage(ADDRESS)
      result.current.importImage(OTHER)
    })
    await waitFor(() => {
      expect(result.current.urls.size).toBe(2)
    })
    expect(revoked).toEqual([])
    unmount()
    expect([...revoked].sort()).toEqual(['blob:made-1', 'blob:made-2'])
  })

  it('revokes every object URL when the opening changes, and shows none of them under the new one', async () => {
    const port = porting()
    const { result, rerender } = renderHook(({ opening }) => useImages(port, opening), { initialProps: { opening: 'first' } })
    act(() => {
      result.current.importImage(ADDRESS)
    })
    await waitFor(() => {
      expect(result.current.urls.size).toBe(1)
    })
    rerender({ opening: 'second' })
    expect(result.current.urls.size).toBe(0)
    expect(revoked).toEqual(['blob:made-1'])

    // The new opening asks again for an address that the old one had.
    act(() => {
      result.current.importImage(ADDRESS)
    })
    await waitFor(() => {
      expect(result.current.urls.get(ADDRESS)).toBe('blob:made-2')
    })
    expect(port.importRemoteImage).toHaveBeenCalledTimes(2)
  })

  it('makes no object URL for an import that ends after the stream has gone', async () => {
    let answer: (image: ImportedImage) => void = () => undefined
    const port = porting(
      () =>
        new Promise<ImportedImage>((resolve) => {
          answer = resolve
        })
    )
    const { result, unmount } = renderHook(() => useImages(port, 'first'))
    act(() => {
      result.current.importImage(ADDRESS)
    })
    unmount()
    await act(async () => {
      answer(imported(ADDRESS))
      await Promise.resolve()
    })
    expect(create).not.toHaveBeenCalled()
  })

  it('keeps the words of a refused import by its address, and takes them away when the person asks again', async () => {
    const port = porting(() => Promise.reject(new Error('The host refused that address.')))
    const { result } = renderHook(() => useImages(port, 'first'))
    act(() => {
      result.current.importImage(ADDRESS)
    })
    await waitFor(() => {
      expect(result.current.failures.get(ADDRESS)).toBe('The host refused that address.')
    })
    expect(result.current.urls.size).toBe(0)

    port.importRemoteImage.mockImplementation((url) => Promise.resolve(imported(url)))
    act(() => {
      result.current.importImage(ADDRESS)
    })
    expect(result.current.failures.has(ADDRESS)).toBe(false)
    await waitFor(() => {
      expect(result.current.urls.get(ADDRESS)).toBe('blob:made-1')
    })
  })
})
