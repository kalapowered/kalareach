/**
 * PNG files for the cases of a session's picture list: a whole file that a decoder takes, a header
 * the host would write, and the ways a file can be wrong. A file made here is a real one: its image
 * data is the zlib stream of every scanline of the claimed size, with the real Adler-32, and every
 * chunk carries its real CRC-32. A case that wants a damaged file cuts or changes a whole one.
 */

import { deflateSync } from 'node:zlib'

import type { SessionImage } from '@kalareach/protocol'

const TABLE = Array.from({ length: 256 }, (_, n) => {
  let c = n
  for (let k = 0; k < 8; k += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
  return c >>> 0
})

function crc32(bytes: Uint8Array): number {
  let c = 0xffffffff
  for (const byte of bytes) c = (TABLE[(c ^ byte) & 0xff] ?? 0) ^ (c >>> 8)
  return (c ^ 0xffffffff) >>> 0
}

function be(value: number): number[] {
  return [(value >>> 24) & 255, (value >>> 16) & 255, (value >>> 8) & 255, value & 255]
}

/** One chunk: its length, its name and data, and the CRC-32 of the two. */
function chunk(name: string, data: Uint8Array, length: number = data.length): Uint8Array {
  const typed = Uint8Array.from([...[...name].map((c) => c.charCodeAt(0)), ...data])
  return Uint8Array.from([...be(length), ...typed, ...be(crc32(typed))])
}

const SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]

/**
 * The bytes of a PNG that is `width` by `height` pixels of 8-bit colour, with every scanline in its
 * image data, grown to `size` bytes by an ancillary chunk when asked. A case that needs a header
 * that is wrong names the header chunk `chunkName` or says it is `headerLength` bytes long, leaves
 * the image data out (`data: false`), splits it over two chunks (`split: true`), or gives the end
 * chunk `end` bytes of data. `fill` is the value of the bytes of the chunk that grows the file.
 */
export function png(
  width: number,
  height: number,
  options: {
    readonly size?: number
    readonly chunkName?: string
    readonly headerLength?: number
    readonly data?: boolean
    readonly split?: boolean
    readonly end?: number
    readonly fill?: number
  } = {}
): Uint8Array {
  const header = Uint8Array.from([...be(width), ...be(height), 8, 2, 0, 0, 0])
  // Each scanline is a filter byte of nought and the pixels of one colour, so a large image stays
  // small once compressed.
  const raw = new Uint8Array(height * (1 + 3 * width))
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) raw.set([224, 120, 48], y * (1 + 3 * width) + 1 + 3 * x)
  }
  const data = deflateSync(raw)
  const middle = Math.max(1, Math.floor(data.length / 2))
  const image =
    options.data === false
      ? []
      : options.split === true
        ? [...chunk('IDAT', data.subarray(0, middle)), ...chunk('IDAT', data.subarray(middle))]
        : [...chunk('IDAT', data)]
  const first = chunk(options.chunkName ?? 'IHDR', header, options.headerLength)
  const head = [...SIGNATURE, ...first]
  const tail = [...image, ...chunk('IEND', new Uint8Array(options.end ?? 0))]
  const wanted = options.size ?? 0
  const length = head.length + tail.length
  if (length >= wanted) return Uint8Array.from([...head, ...tail])
  // Grown by one ancillary chunk, which a decoder skips: 12 bytes of it are its own framing.
  const filler = chunk('tEXt', new Uint8Array(wanted - length - 12).fill(options.fill ?? 0))
  return Uint8Array.from([...head, ...filler, ...tail])
}

/** Where the data of the first chunk named `name` begins, or -1. */
export function where(bytes: Uint8Array, name: string): number {
  let at = SIGNATURE.length
  while (at + 12 <= bytes.length) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
    const length = view.getUint32(at)
    const type = String.fromCharCode(...bytes.subarray(at + 4, at + 8))
    if (type === name) return at + 8
    at += 12 + length
  }
  return -1
}

/** The first `length` bytes of `bytes`: a file cut short. */
export function cut(bytes: Uint8Array, length: number): Uint8Array {
  return bytes.slice(0, length)
}

/** `bytes` with the byte at `at` changed: a file damaged in transit. */
export function flip(bytes: Uint8Array, at: number): Uint8Array {
  const changed = bytes.slice()
  changed[at] = (changed[at] ?? 0) ^ 0xff
  return changed
}

/** Unpadded base64url, as the protocol writes bytes. */
export function base64url(bytes: Uint8Array): string {
  return btoa(String.fromCharCode(...bytes)).replaceAll('+', '-').replaceAll('/', '_').replace(/=+$/, '')
}

export const OTHER_ENVIRONMENT = '3f1a2c40-11aa-4b2c-9d3e-0000000000ff'
export const OTHER_SESSION = '8a7b6c50-22bb-4c3d-8e4f-0000000009ff'

/** One listed file. Every option has the value of a picture the page draws. */
export function listed(
  environmentId: string,
  sessionId: string,
  n: number,
  options: {
    readonly name?: string
    readonly environment?: string
    readonly session?: string | null
    readonly presented?: boolean
    readonly preview?: null | {
      readonly bytes?: Uint8Array
      readonly thumbnail?: string
      readonly width?: string
      readonly height?: string
    }
  } = {}
): SessionImage {
  const bytes = options.preview?.bytes ?? png(8, 8)
  const id = `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`
  return {
    sent_at_ms: String(2_000_000 - n),
    handle: {
      environment_id: options.environment ?? environmentId,
      transfer_id: id,
      session_id: options.session === undefined ? sessionId : options.session,
      byte_len: '1',
      content_digest: 'b'.repeat(43),
      declared_media_type: 'image/png',
      original_file_name: options.name ?? `shot-${String(n)}.png`,
      preview:
        options.preview === null
          ? null
          : {
              source_format: 'png',
              source_width: '8',
              source_height: '8',
              width: options.preview?.width ?? '8',
              height: options.preview?.height ?? '8',
              thumbnail: options.preview?.thumbnail ?? base64url(bytes)
            },
      presented_as_image: options.presented ?? true,
      published_at_ms: '1',
      expires_at_ms: '2',
      submitted: true
    }
  }
}
