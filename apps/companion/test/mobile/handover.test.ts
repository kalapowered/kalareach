/**
 * How a picked file is read for the hand-over to native code (KR-REQ-13.17): bytes on an iPhone and on
 * the desktop, base64 text on an Android phone, whose web view gives a scheme handler no request
 * body, so the framework would send bytes there as a JSON array of numbers that native code does
 * not take. A file the web view cannot read is told apart from every other failure.
 */

import { afterEach, describe, expect, it, vi } from 'vitest'

import { readHanded, UnreadableFile } from '../../src/mobile/model/handover'

const SAMPLE = new Uint8Array([0, 1, 2, 250, 251, 252, 253, 254, 255])

afterEach(() => {
  vi.restoreAllMocks()
})

describe('reading a picked file for the hand-over', () => {
  it('reads base64 text on Android, whose decode is the file and whose size is the file’s', async () => {
    const handed = await readHanded(new File([SAMPLE], 'pic.png'), 'pic.png', 'android')
    expect(handed).toMatchObject({ name: 'pic.png', byteLen: SAMPLE.length })
    if (!('base64' in handed)) throw new Error('not text')
    expect([...Uint8Array.from(atob(handed.base64), (each) => each.charCodeAt(0))]).toEqual([...SAMPLE])
    expect(handed.base64).not.toMatch(/^data:/)
  })

  it('reads an empty file on Android as empty text', async () => {
    const handed = await readHanded(new File([], 'empty.txt'), 'empty.txt', 'android')
    expect(handed).toEqual({ name: 'empty.txt', base64: '', byteLen: 0 })
  })

  it.each(['ios', 'desktop'] as const)('reads bytes on %s', async (surface) => {
    const handed = await readHanded(new File([SAMPLE], 'pic.png'), 'pic.png', surface)
    if (!('bytes' in handed)) throw new Error('not bytes')
    expect([...handed.bytes]).toEqual([...SAMPLE])
  })

  it.each(['ios', 'android'] as const)('says a file the web view cannot read is unreadable, on %s', async (surface) => {
    vi.spyOn(File.prototype, 'arrayBuffer').mockRejectedValue(new Error('EFAULT'))
    vi.spyOn(FileReader.prototype, 'readAsDataURL').mockImplementation(function (this: FileReader) {
      queueMicrotask(() => {
        this.onerror?.(new ProgressEvent('error') as ProgressEvent<FileReader>)
      })
    })
    await expect(readHanded(new File([SAMPLE], 'pic.png'), 'pic.png', surface)).rejects.toBeInstanceOf(UnreadableFile)
  })
})
