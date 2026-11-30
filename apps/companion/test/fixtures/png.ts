/**
 * PNG files for the cases of a session's picture list: a header the host would write, a small image
 * behind it, and the ways a header can be wrong. The checksums are real, so a browser would decode
 * what a case calls valid.
 */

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

function chunk(
  type: string,
  data: Uint8Array,
  name: string = type,
  length: number = data.length
): Uint8Array {
  const typed = Uint8Array.from([...[...name].map((c) => c.charCodeAt(0)), ...data])
  void type
  return Uint8Array.from([...be(length), ...typed, ...be(crc32(typed))])
}

/**
 * The bytes of a PNG whose header says `width` by `height`, grown to `size` bytes when asked, with
 * the header chunk named `chunkName` or saying it is `headerLength` bytes long when a case needs
 * one that is wrong.
 */
export function png(
  width: number,
  height: number,
  options: {
    readonly size?: number
    readonly chunkName?: string
    readonly headerLength?: number
  } = {}
): Uint8Array {
  const header = Uint8Array.from([...be(width), ...be(height), 8, 2, 0, 0, 0])
  // One scanline of black: enough for a decoder, and small.
  const raw = Uint8Array.from([0, 0, 0, 0])
  const stored = Uint8Array.from([0x78, 0x01, 1, 4, 0, 0xfb, 0xff, ...raw, ...be(5)])
  const head = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a,
    ...chunk('IHDR', header, options.chunkName ?? 'IHDR', options.headerLength),
    ...chunk('IDAT', stored),
    ...chunk('IEND', new Uint8Array())
  ]
  const wanted = options.size ?? 0
  if (head.length >= wanted) return Uint8Array.from(head)
  // Grown by one ancillary chunk, which a decoder skips: 12 bytes of it are its own framing.
  const filler = chunk('tEXt', new Uint8Array(wanted - head.length - 12))
  return Uint8Array.from([...head.slice(0, 33), ...filler, ...head.slice(33)])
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
    readonly preview?: null | { readonly bytes: Uint8Array; readonly width?: string; readonly height?: string }
  } = {}
): SessionImage {
  const bytes = options.preview === undefined ? png(8, 8) : options.preview?.bytes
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
        bytes === undefined || options.preview === null
          ? null
          : {
              source_format: 'png',
              source_width: '8',
              source_height: '8',
              width: options.preview?.width ?? '8',
              height: options.preview?.height ?? '8',
              thumbnail: base64url(bytes)
            },
      presented_as_image: options.presented ?? true,
      published_at_ms: '1',
      expires_at_ms: '2',
      submitted: true
    }
  }
}
