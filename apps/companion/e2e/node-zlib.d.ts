/**
 * The compression the cases of a session's picture list use to make a PNG whose image data is a real
 * zlib stream, and to check that a stream and a chunk are whole.
 *
 * Declared for those cases and no other file: the component tests are type-checked with the
 * interface's own settings, which carry no Node types, for the same reason as the declarations beside
 * this one.
 */
declare module 'node:zlib' {
  export function deflateSync(bytes: Uint8Array): Uint8Array
  /** Throws where the stream is cut, damaged or fails its Adler-32. */
  export function inflateSync(bytes: Uint8Array): Uint8Array
  export function crc32(bytes: Uint8Array): number
}
