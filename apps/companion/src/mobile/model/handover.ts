/**
 * Reads a picked file for the hand-over to native code.
 *
 * An iPhone and the desktop hand over the bytes as the call's raw body. On Android the web view
 * gives a scheme handler no request body, so the framework sends the call as JSON text, in which
 * bytes would be a JSON array of numbers: far larger, and not a body native code takes. The file is
 * handed over there as base64 text, read straight from the picked file, so that no second copy of
 * its bytes is made on the way.
 */

import type { HandedFile } from '../../host/port'
import type { Surface } from '../platform'

/** The web view could not read the picked file, which happens for a file its provider will not give it. */
export class UnreadableFile extends Error {
  constructor() {
    super('the picked file could not be read')
    this.name = 'UnreadableFile'
  }
}

/** Whether `failure` is the web view's failure to read the picked file. */
export function isUnreadable(failure: unknown): boolean {
  return failure instanceof UnreadableFile
}

/** Reads `file` as the form its `surface` hands over: base64 text on Android, bytes elsewhere. */
export async function readHanded(file: File, name: string, surface: Surface): Promise<HandedFile> {
  try {
    if (surface === 'android') return { name, base64: await base64Of(file), byteLen: file.size }
    return { name, bytes: new Uint8Array(await file.arrayBuffer()) }
  } catch {
    throw new UnreadableFile()
  }
}

/** The file's content as base64 text: the data URL's payload, with no prefix. */
function base64Of(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => {
      const url = reader.result
      if (typeof url !== 'string') {
        reject(new Error('the file was not read as text'))
        return
      }
      // An empty file reads as `data:` with no payload, and perhaps with no comma.
      const comma = url.indexOf(',')
      resolve(comma < 0 ? '' : url.slice(comma + 1))
    }
    reader.onerror = () => {
      reject(reader.error ?? new Error('the file was not read'))
    }
    reader.readAsDataURL(file)
  })
}
