/**
 * The pictures a session lists on the phone (KR-REQ-13.22): a picture is drawn only from a thumbnail
 * the page has checked, what is held belongs to one attempt of one connection and opening, and every
 * limit and every clear holds. The model's cases call its functions; the screen's cases render the
 * list over the fake host, which lists pages the way the host does.
 */

import { crc32, inflateSync } from 'node:zlib'
import { useState, type ReactNode } from 'react'
import { describe, expect, it } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'

import { AppProvider } from '../src/app/state'
import { useSessionOpening } from '../src/app/opening'
import { useSessionImages } from '../src/app/session-images'
import { fakeHost } from '../src/host/fake'
import { MobileSession } from '../src/mobile/views/MobileSession'
import { SessionImagesPanel } from '../src/mobile/components/session-images'
import { useLifecycle } from '../src/mobile/useLifecycle'
import {
  HELD_MAX_BYTES,
  HELD_MAX_ENTRIES,
  NO_LISTING,
  askFor,
  begin,
  clear,
  settle,
  undraw,
  type Listing,
  type PageReply
} from '../src/model/session-images'
import { OTHER_ENVIRONMENT, OTHER_SESSION, base64url, cut, flip, listed, png, where } from './fixtures/png'

const S = '8a7b6c50-22bb-4c3d-8e4f-000000000101'
const ENV = '3f1a2c40-11aa-4b2c-9d3e-000000000001'
const FROM = { environmentId: ENV, sessionId: S }
const CURSOR = { sent_at_ms: '1', transfer_id: '00000000-0000-4000-8000-0000000000aa' }

function served(numbers: readonly number[], next: typeof CURSOR | null = null): PageReply {
  return { state: 'served', list: { images: numbers.map((n) => listed(ENV, S, n)), next } }
}

function names(listing: Listing): string[] {
  return listing.entries.map((entry) => entry.name)
}

/** The first page applied: the state of a list a person has read. */
function read(numbers: readonly number[], next: typeof CURSOR | null = null): Listing {
  const started = begin(NO_LISTING)
  return settle(started, askFor(started, 'g', null), { generation: 'g' }, served(numbers, next), FROM)
}

/** One bad file beside a good one: the good one is drawn and the bad one is its name. */
function beside(bad: Parameters<typeof listed>[3]): Listing {
  const started = begin(NO_LISTING)
  const reply: PageReply = {
    state: 'served',
    list: { images: [listed(ENV, S, 1), listed(ENV, S, 2, { name: 'bad.png', ...bad })], next: null }
  }
  return settle(started, askFor(started, 'g', null), { generation: 'g' }, reply, FROM)
}

const reasonOf = (bad: Parameters<typeof listed>[3]) => beside(bad).entries[1]?.reason
const drawnOf = (bad: Parameters<typeof listed>[3]) => beside(bad).entries[1]?.picture !== null

describe("the page's own check of a listed thumbnail", () => {
  it('draws a picture from a thumbnail the host made, and holds its bytes whole', () => {
    const bytes = png(8, 8)
    const listing = read([1])
    expect(listing.entries).toHaveLength(1)
    expect(listing.entries[0]?.picture?.address).toBe(`data:image/png;base64,${btoa(String.fromCharCode(...bytes))}`)
    expect(listing.entries[0]?.picture?.bytes).toBe(bytes.length)
  })

  it("shows another environment's handle as a chip, beside a picture", () => {
    const listing = beside({ environment: OTHER_ENVIRONMENT })
    expect(listing.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    expect(names(listing)[1]).toBe('bad.png')
  })

  it("shows another session's handle as a chip, beside a picture", () => {
    const listing = beside({ session: OTHER_SESSION })
    expect(listing.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
  })

  it('shows a file the host did not present as an image as a chip, beside a picture', () => {
    const listing = beside({ presented: false })
    expect(listing.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
  })

  it('shows a file with no preview as a chip, beside a picture', () => {
    const listing = beside({ preview: null })
    expect(listing.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
  })

  it('shows a thumbnail that is not a PNG as a chip, beside a picture', () => {
    const jpeg = Uint8Array.from({ length: 64 }, (_, i) => (i < 3 ? [0xff, 0xd8, 0xff][i] ?? 0 : 7))
    const listing = beside({ preview: { bytes: jpeg } })
    expect(listing.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    // Everything else about it is a PNG's: only the first byte of its signature is not.
    const unsigned = png(8, 8)
    unsigned[0] = 0x88
    const marked = beside({ preview: { bytes: unsigned } })
    expect(marked.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
  })

  it('shows a thumbnail whose header is wider or taller than 512 as a chip, and a 512 one as a picture', () => {
    const claimed = beside({ preview: { bytes: png(513, 64), width: '64', height: '64' } })
    expect(claimed.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const wide = beside({ preview: { bytes: png(513, 64), width: '513', height: '64' } })
    expect(wide.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const tall = beside({ preview: { bytes: png(64, 513), width: '64', height: '513' } })
    expect(tall.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const edge = beside({ preview: { bytes: png(512, 512), width: '512', height: '512' } })
    expect(edge.entries.map((entry) => entry.picture !== null)).toEqual([true, true])
  })

  it('shows a thumbnail over 48 KiB as a chip, and one of exactly 48 KiB as a picture', () => {
    const over = beside({ preview: { bytes: png(8, 8, { size: 48 * 1024 + 1 }) } })
    expect(over.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const exact = beside({ preview: { bytes: png(8, 8, { size: 48 * 1024 }) } })
    expect(exact.entries.map((entry) => entry.picture !== null)).toEqual([true, true])
  })

  it('shows a thumbnail whose header says another size than the preview claims as a chip', () => {
    const listing = beside({ preview: { bytes: png(8, 8), width: '16', height: '16' } })
    expect(listing.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const wider = beside({ preview: { bytes: png(8, 8), width: '16', height: '8' } })
    expect(wider.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const taller = beside({ preview: { bytes: png(8, 8), width: '8', height: '16' } })
    expect(taller.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
  })

  it('shows a thumbnail with a short header, or a header chunk of another name, as a chip', () => {
    // A header cut short is read as far as it goes and not past it.
    expect(() => beside({ preview: { bytes: png(8, 8).subarray(0, 20) } })).not.toThrow()
    const short = beside({ preview: { bytes: png(8, 8).subarray(0, 20) } })
    expect(short.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const named = beside({ preview: { bytes: png(8, 8, { chunkName: 'IHDX' }) } })
    expect(named.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const sized = beside({ preview: { bytes: png(8, 8, { headerLength: 12 }) } })
    expect(sized.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    // Each is a file that is not a PNG, not one that is cut or changed.
    expect([short, named, sized].map((listing) => listing.entries[1]?.reason)).toEqual([
      'not-a-png',
      'not-a-png',
      'not-a-png'
    ])
  })

  it('shows a thumbnail whose header says a width or a height of nought as a chip', () => {
    const flat = beside({ preview: { bytes: png(0, 8), width: '0', height: '8' } })
    expect(flat.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
    const thin = beside({ preview: { bytes: png(8, 0), width: '8', height: '0' } })
    expect(thin.entries.map((entry) => entry.picture !== null)).toEqual([true, false])
  })
})

describe('the fixtures are the files a decoder takes', () => {
  it('has the image data of every scanline, the real Adler-32 and the real CRC-32 of every chunk', () => {
    for (const [width, height] of [[1, 1], [8, 8], [64, 33], [512, 512]] as const) {
      const bytes = png(width, height)
      const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
      const data: number[] = []
      let at = 8
      let last = ''
      while (at < bytes.length) {
        const length = view.getUint32(at)
        const typed = bytes.subarray(at + 4, at + 8 + length)
        expect(view.getUint32(at + 8 + length)).toBe(crc32(typed))
        last = String.fromCharCode(...typed.subarray(0, 4))
        if (last === 'IDAT') data.push(...typed.subarray(4))
        at += 12 + length
      }
      expect(last).toBe('IEND')
      // Inflating checks the stream and its Adler-32; the raw bytes are the claimed size's.
      expect(inflateSync(Uint8Array.from(data)).length).toBe(height * (1 + 3 * width))
    }
  })

  it('cuts and changes a whole file so that a decoder does not take it', () => {
    const good = png(8, 8)
    const at = where(good, 'IDAT')
    const view = (bytes: Uint8Array) => new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength)
    const length = view(good).getUint32(at - 8)
    expect(inflateSync(good.subarray(at, at + length))).toHaveLength(8 * (1 + 3 * 8))
    expect(() => inflateSync(good.subarray(at, at + length - 4))).toThrow()
    const changed = flip(good, at + 2)
    expect(crc32(good.subarray(at - 4, at + length))).toBe(view(good).getUint32(at + length))
    expect(crc32(changed.subarray(at - 4, at + length))).not.toBe(view(changed).getUint32(at + length))
  })
})

describe('why a file is shown as its name', () => {
  it('says so for each file the page does not draw', () => {
    expect(beside({}).entries.map((entry) => entry.reason)).toEqual([null, null])
    expect(reasonOf({ environment: OTHER_ENVIRONMENT })).toBe('another-session')
    expect(reasonOf({ session: OTHER_SESSION })).toBe('another-session')
    expect(reasonOf({ presented: false })).toBe('not-an-image')
    expect(reasonOf({ preview: null })).toBe('no-preview')
    expect(reasonOf({ preview: { bytes: Uint8Array.from({ length: 64 }, () => 7) } })).toBe('not-a-png')
    expect(reasonOf({ preview: { bytes: png(8, 8).subarray(0, 20) } })).toBe('not-a-png')
    expect(reasonOf({ preview: { bytes: png(8, 8, { chunkName: 'IHDX' }) } })).toBe('not-a-png')
    expect(reasonOf({ preview: { bytes: png(0, 8), width: '0', height: '8' } })).toBe('not-a-png')
    expect(reasonOf({ preview: { bytes: png(8, 8, { size: 48 * 1024 + 1 }) } })).toBe('too-large')
    expect(reasonOf({ preview: { bytes: png(513, 64), width: '513', height: '64' } })).toBe('too-large')
    expect(reasonOf({ preview: { bytes: png(8, 8), width: '16', height: '16' } })).toBe('size-differs')
  })
})

describe('a thumbnail whose file is not whole', () => {
  const good = png(8, 8)
  const data = where(good, 'IDAT')

  it('draws a whole file, however its image data is split and whatever chunk is added to it', () => {
    expect(drawnOf({ preview: { bytes: good } })).toBe(true)
    expect(drawnOf({ preview: { bytes: png(8, 8, { split: true }) } })).toBe(true)
    expect(drawnOf({ preview: { bytes: png(8, 8, { size: 400, fill: 7 }) } })).toBe(true)
    expect(drawnOf({ preview: { bytes: png(1, 1), width: '1', height: '1' } })).toBe(true)
  })

  it('shows a file that is cut short as a chip that could not be shown', () => {
    // 33 bytes are the header alone. A cut of 34 to 36 leaves one to three bytes of the next chunk,
    // too few to hold its length: they are not read, and the file is a chip.
    for (const length of [33, 34, 35, 36, data + 3, good.length - 12, good.length - 1]) {
      const bytes = cut(good, length)
      expect(() => beside({ preview: { bytes } })).not.toThrow()
      expect(drawnOf({ preview: { bytes } })).toBe(false)
      expect(reasonOf({ preview: { bytes } })).toBe('not-shown')
    }
  })

  it('shows a file with a changed byte as a chip, in its header, its image data or its end', () => {
    for (const at of [24, data + 2, good.length - 1]) {
      const bytes = flip(good, at)
      expect(drawnOf({ preview: { bytes } })).toBe(false)
      expect(reasonOf({ preview: { bytes } })).toBe('not-shown')
    }
  })

  it('shows a file whose chunk says it is longer than the file as a chip', () => {
    const bytes = flip(good, data - 8)
    // The chunk is not read past the end of the file.
    expect(() => beside({ preview: { bytes } })).not.toThrow()
    expect(drawnOf({ preview: { bytes } })).toBe(false)
    expect(reasonOf({ preview: { bytes } })).toBe('not-shown')
  })

  it('shows a file with no image data as a chip', () => {
    expect(reasonOf({ preview: { bytes: png(8, 8, { data: false }) } })).toBe('not-shown')
  })

  it('shows a file with bytes after its end chunk as a chip', () => {
    expect(reasonOf({ preview: { bytes: Uint8Array.from([...good, 0]) } })).toBe('not-shown')
  })

  it('shows a file whose end chunk holds data as a chip', () => {
    expect(reasonOf({ preview: { bytes: png(8, 8, { end: 1 }) } })).toBe('not-shown')
  })
})

describe('the text a thumbnail is sent as', () => {
  const bytes = png(8, 8, { size: 401, fill: 0xfb })
  const url = base64url(bytes)
  const standard = btoa(String.fromCharCode(...bytes)).replace(/=+$/, '')

  it('is unpadded base64url, and a file whose text uses both of its own characters is drawn', () => {
    expect(url).toMatch(/-/)
    expect(url).toMatch(/_/)
    expect(drawnOf({ preview: { thumbnail: url } })).toBe(true)
  })

  it('is not the standard alphabet, whatever the bytes are', () => {
    expect(standard).toMatch(/\+/)
    expect(standard).toMatch(/\//)
    expect(drawnOf({ preview: { thumbnail: standard } })).toBe(false)
    expect(reasonOf({ preview: { thumbnail: standard } })).toBe('not-a-png')
  })

  it('is not padded', () => {
    const padded = url + '='.repeat((4 - (url.length % 4)) % 4)
    expect(padded).not.toBe(url)
    expect(drawnOf({ preview: { thumbnail: padded } })).toBe(false)
    expect(reasonOf({ preview: { thumbnail: padded } })).toBe('not-a-png')
  })

  it('is not empty, and holds no other character', () => {
    for (const thumbnail of ['', `${url}\n`, ` ${url}`, `${url.slice(0, 40)}$${url.slice(41)}`]) {
      expect(reasonOf({ preview: { thumbnail } })).toBe('not-a-png')
    }
  })

  it('is too large, whatever it holds, once it is more than twice the bytes a thumbnail may have', () => {
    const limit = 2 * 48 * 1024
    expect(reasonOf({ preview: { thumbnail: '$'.repeat(limit + 1) } })).toBe('too-large')
    // At the limit the text is read, and this text is not base64url.
    expect(reasonOf({ preview: { thumbnail: '$'.repeat(limit) } })).toBe('not-a-png')
  })
})

describe('a picture the platform could not decode', () => {
  /** A failure of the picture that `listing` holds for `key`, told under the connection `g`. */
  const failureOf = (listing: Listing, key: string) => ({
    generation: 'g',
    address: listing.entries.find((entry) => entry.key === key)?.picture?.address ?? ''
  })
  /** The host's list of file 1 again, with another thumbnail than `served([1])` gives it. */
  const otherThumbnail: PageReply = {
    state: 'served',
    list: { images: [listed(ENV, S, 1, { preview: { bytes: png(8, 8, { size: 256 }) } })], next: null }
  }
  const listedAgain = (listing: Listing, reply: PageReply): Listing => {
    const started = begin(listing)
    return settle(started, askFor(started, 'g', null), { generation: 'g' }, reply, FROM)
  }

  it('becomes its name with the reason, frees its bytes and leaves the others where they are', () => {
    const listing = read([1, 2, 3])
    const key = listing.entries[1]?.key ?? ''
    const after = undraw(listing, failureOf(listing, key), { generation: 'g' }, key)
    expect(after.entries.map((entry) => entry.picture !== null)).toEqual([true, false, true])
    expect(after.entries[1]?.reason).toBe('not-shown')
    expect(names(after)).toEqual(names(listing))
    expect(after.bytes).toBe(listing.bytes - png(8, 8).length)
    expect(after.attempt).toBe(listing.attempt)
    expect(after.status).toBe('listed')
  })

  it('stays its name when a later listing gives the file the same thumbnail, under any attempt', () => {
    const listing = read([1, 2])
    const key = listing.entries[0]?.key ?? ''
    const failed = undraw(listing, failureOf(listing, key), { generation: 'g' }, key)
    const again = listedAgain(listedAgain(failed, served([1, 2])), served([1, 2]))
    expect(again.entries.map((entry) => entry.picture !== null)).toEqual([false, true])
    expect(again.entries[0]?.reason).toBe('not-shown')
    expect(again.bytes).toBe(png(8, 8).length)
  })

  it('is drawn again when a later listing gives the file another thumbnail', () => {
    const listing = read([1, 2])
    const key = listing.entries[0]?.key ?? ''
    const failed = undraw(listing, failureOf(listing, key), { generation: 'g' }, key)
    const again = listedAgain(failed, otherThumbnail)
    expect(again.entries.map((entry) => entry.picture !== null)).toEqual([true])
    expect(again.entries[0]?.picture?.address).not.toBe(listing.entries[0]?.picture?.address)
  })

  it('is forgotten when a first page does not hold the file, and drawn when the file comes back', () => {
    const listing = read([1, 2])
    const key = listing.entries[0]?.key ?? ''
    const failed = undraw(listing, failureOf(listing, key), { generation: 'g' }, key)
    const without = listedAgain(failed, served([2]))
    expect(listedAgain(without, served([1, 2])).entries.map((entry) => entry.picture !== null)).toEqual([
      true,
      true
    ])
  })

  it('is forgotten when the set is cleared', () => {
    const listing = read([1])
    const key = listing.entries[0]?.key ?? ''
    const failed = undraw(listing, failureOf(listing, key), { generation: 'g' }, key)
    expect(listedAgain(clear(failed), served([1])).entries[0]?.picture).not.toBeNull()
  })

  it('changes nothing when the set no longer holds the thumbnail that failed for the key', () => {
    const first = read([1])
    const key = first.entries[0]?.key ?? ''
    const failure = failureOf(first, key)
    const newer = listedAgain(first, otherThumbnail)
    expect(newer.entries[0]?.picture).not.toBeNull()
    expect(undraw(newer, failure, { generation: 'g' }, key)).toBe(newer)
  })

  it('is dropped when the picture was drawn under another connection or opening', () => {
    const listing = read([1])
    const key = listing.entries[0]?.key ?? ''
    expect(undraw(listing, { ...failureOf(listing, key), generation: 'old' }, { generation: 'g' }, key)).toBe(listing)
  })

  it('changes nothing for a key it does not hold, or a file that is a chip already', () => {
    const listing = beside({ presented: false })
    const chipKey = listing.entries[1]?.key ?? ''
    const failure = failureOf(listing, listing.entries[0]?.key ?? '')
    // Neither is read past: no entry is found for the first, and the second has no picture.
    expect(() => undraw(listing, failure, { generation: 'g' }, 'no-such-key')).not.toThrow()
    expect(undraw(listing, failure, { generation: 'g' }, 'no-such-key')).toBe(listing)
    expect(() => undraw(listing, failure, { generation: 'g' }, chipKey)).not.toThrow()
    expect(undraw(listing, failure, { generation: 'g' }, chipKey)).toBe(listing)
  })
})

describe('what the phone holds of a list', () => {
  it('holds at most 64 entries and asks for no page once it holds them', () => {
    const many = Array.from({ length: 70 }, (_, i) => i + 1)
    const listing = read(many, CURSOR)
    expect(listing.entries).toHaveLength(HELD_MAX_ENTRIES)
    expect(listing.next).toBeNull()
    expect(listing.capped).toBe(true)
    const next = settle(
      listing,
      askFor(listing, 'g', CURSOR),
      { generation: 'g' },
      served([71]),
      FROM
    )
    expect(next.entries).toHaveLength(HELD_MAX_ENTRIES)
  })

  it('holds at most 3 MiB of thumbnails, whatever the count allows', () => {
    const big = (n: number) => listed(ENV, S, n, { preview: { bytes: png(8, 8, { size: 48 * 1024 }) } })
    const started = begin(NO_LISTING)
    const reply: PageReply = {
      state: 'served',
      list: { images: Array.from({ length: 70 }, (_, i) => big(i + 1)), next: CURSOR }
    }
    const limits = { entries: 1000, bytes: HELD_MAX_BYTES }
    const listing = settle(started, askFor(started, 'g', null), { generation: 'g' }, reply, FROM, limits)
    expect(listing.bytes).toBe(HELD_MAX_BYTES)
    expect(listing.entries).toHaveLength(64)
    expect(listing.next).toBeNull()
  })

  it('keeps the newest entries and the pages in order', () => {
    const first = read([1, 2], CURSOR)
    const next = settle(first, askFor(first, 'g', CURSOR), { generation: 'g' }, served([3]), FROM)
    expect(names(next)).toEqual(['shot-1.png', 'shot-2.png', 'shot-3.png'])
  })

  it('replaces the held set with a new listing, so a file the host withdrew is gone', () => {
    const before = read([1, 2])
    const started = begin(before)
    const after = settle(started, askFor(started, 'g', null), { generation: 'g' }, served([2]), FROM)
    expect(names(after)).toEqual(['shot-2.png'])
    expect(after.bytes).toBe(png(8, 8).length)
  })

  it('asks for no page when a page fills the set exactly, and holds the 64 it was given', () => {
    const exact = Array.from({ length: HELD_MAX_ENTRIES }, (_, i) => i + 1)
    const listing = read(exact, CURSOR)
    expect(listing.entries).toHaveLength(HELD_MAX_ENTRIES)
    expect(listing.next).toBeNull()
    expect(listing.capped).toBe(true)
    const whole = read(exact)
    expect(whole.capped).toBe(false)
  })

  it('drops a reply asked under another connection or opening, whatever its attempt', () => {
    const started = begin(NO_LISTING)
    const ask = askFor(started, 'old', null)
    expect(settle(started, ask, { generation: 'new' }, served([1]), FROM)).toBe(started)
    expect(settle(started, ask, { generation: 'old' }, served([1]), FROM).entries).toHaveLength(1)
  })

  it('clears the set and raises the attempt when it is cleared', () => {
    const held = read([1, 2], CURSOR)
    const cleared = clear(held)
    expect(cleared.entries).toHaveLength(0)
    expect(cleared.next).toBeNull()
    expect(cleared.attempt).toBeGreaterThan(held.attempt)
  })
})

describe('a reply of an attempt that has ended changes nothing', () => {
  it('drops a delayed page of an earlier listing after a newer first page removed a file', () => {
    const first = read([1, 2], CURSOR)
    const late = askFor(first, 'g', CURSOR)
    const started = begin(first)
    const newer = settle(started, askFor(started, 'g', null), { generation: 'g' }, served([2]), FROM)
    const after = settle(newer, late, { generation: 'g' }, served([3]), FROM)
    expect(names(after)).toEqual(['shot-2.png'])
    expect(after.attempt).toBe(newer.attempt)
  })

  it('drops the cursor of an earlier attempt when a new listing begins', () => {
    const first = read([1, 2], CURSOR)
    expect(first.next).toEqual(CURSOR)
    expect(begin(first).next).toBeNull()
  })

  it('drops a delayed reply of a twin request of the first page after the first page replaced the set', () => {
    const started = begin(NO_LISTING)
    const ask = askFor(started, 'g', null)
    const applied = settle(started, ask, { generation: 'g' }, served([1]), FROM)
    const late = settle(applied, ask, { generation: 'g' }, served([2]), FROM)
    expect(names(late)).toEqual(['shot-1.png'])
  })

  it('drops a delayed page after a refusal, and does not refill the set', () => {
    const first = read([1, 2], CURSOR)
    const one = askFor(first, 'g', CURSOR)
    const two = askFor(first, 'g', CURSOR)
    const refused = settle(first, one, { generation: 'g' }, { state: 'failed', words: 'No.' }, FROM)
    expect(refused.status).toBe('refused')
    const after = settle(refused, two, { generation: 'g' }, served([3]), FROM)
    expect(after.entries).toHaveLength(0)
    expect(after.status).toBe('refused')
  })

  it('drops a delayed page after a clear, and does not refill the set', () => {
    const first = read([1, 2], CURSOR)
    expect(first.entries).toHaveLength(2)
    const late = askFor(first, 'g', CURSOR)
    const after = settle(clear(first), late, { generation: 'g' }, served([3]), FROM)
    expect(after.entries).toHaveLength(0)
  })

  it('drops a delayed failure of an earlier attempt, leaving the set and the attempt as they are', () => {
    const first = read([1, 2], CURSOR)
    const late = askFor(first, 'g', CURSOR)
    const started = begin(first)
    const after = settle(started, late, { generation: 'g' }, { state: 'failed', words: 'Too late.' }, FROM)
    expect(after).toBe(started)
    expect(after.entries).toHaveLength(2)
    expect(after.attempt).toBe(started.attempt)
  })

  it('drops the set at a refusal, and at a host that does not list the pictures', () => {
    const first = read([1, 2], CURSOR)
    const refused = settle(first, askFor(first, 'g', CURSOR), { generation: 'g' }, { state: 'failed', words: 'No.' }, FROM)
    expect(refused.entries).toHaveLength(0)
    expect(refused.words).toBe('No.')
    const old = settle(first, askFor(first, 'g', CURSOR), { generation: 'g' }, { state: 'not_served' }, FROM)
    expect(old.entries).toHaveLength(0)
    expect(old.status).toBe('not_served')
  })
})

// The screen: the list over the fake host, read the way the phone reads it.

async function world() {
  const { port, controls } = fakeHost()
  const environment = (await port.connectionState()).environment_id ?? ENV
  return { port, controls, environment }
}

function Pictures({ sessionId, over }: { readonly sessionId: string; readonly over?: boolean }): ReactNode {
  const { record, retry } = useSessionOpening(sessionId, null)
  const [ended, setEnded] = useState(false)
  const images = useSessionImages({
    sessionId,
    token: record?.token ?? null,
    running: record?.standing?.state === 'open' && !ended && over !== true
  })
  return (
    <>
      <div data-testid="held" data-held={String(images.listing.entries.length)} />
      <button type="button" onClick={retry}>
        replace opening
      </button>
      <button
        type="button"
        onClick={() => {
          setEnded(true)
        }}
      >
        end session
      </button>
      <SessionImagesPanel images={images} target={44} />
    </>
  )
}

/** The list under an opening that the caller names, as a screen is given one. */
function Reading({ token }: { readonly token: string }): ReactNode {
  const images = useSessionImages({ sessionId: S, token, running: true })
  return (
    <>
      <div data-testid="held" data-held={String(images.listing.entries.length)} />
      <SessionImagesPanel images={images} target={44} />
    </>
  )
}

async function opened(w: Awaited<ReturnType<typeof world>>, images: (env: string) => ReturnType<typeof listed>[]) {
  w.controls.images.set(S, images(w.environment))
  const view = render(
    <AppProvider port={w.port}>
      <Pictures sessionId={S} />
    </AppProvider>
  )
  await userEvent.click(await screen.findByTestId('session-images-toggle'))
  await screen.findByTestId('session-images-list')
  return view
}

const held = () => screen.getByTestId('held').getAttribute('data-held')
const pictures = () => screen.queryAllByTestId('session-image')

describe("the phone's list of a session's pictures", () => {
  it('draws the picture a listed handle carries, with the bytes the host sent', async () => {
    const w = await world()
    w.controls.images.set(S, [listed(w.environment, S, 1, { name: 'first.png' })])
    function OnSession(): ReactNode {
      const lifecycle = useLifecycle(null)
      return (
        <MobileSession
          sessionId={S}
          surface="ios"
          lifecycle={lifecycle}
          connected={true}
          onBack={() => undefined}
        />
      )
    }
    render(
      <AppProvider port={w.port}>
        <OnSession />
      </AppProvider>
    )
    const toggle = await screen.findByRole('button', { name: 'Pictures in this session', expanded: false })
    expect(toggle).not.toHaveAttribute('aria-controls')
    expect(w.controls.images.asked).toHaveLength(0)
    await userEvent.click(toggle)
    const list = await screen.findByTestId('session-images-list')
    expect(toggle).toHaveAttribute('aria-expanded', 'true')
    expect(document.getElementById(toggle.getAttribute('aria-controls') ?? '')).toContainElement(list)
    const drawn = pictures()
    expect(drawn).toHaveLength(1)
    const sent = png(8, 8)
    const address = drawn[0]?.getAttribute('src') ?? ''
    expect(Uint8Array.from(atob(address.split(',')[1] ?? ''), (c) => c.charCodeAt(0))).toEqual(sent)
    expect(screen.getByText('first.png')).toBeInTheDocument()
    cleanup()
  })

  it('shows a file the page could not check as its name, in the same list as a picture', async () => {
    const w = await world()
    await opened(w, (env) => [
      listed(env, S, 1),
      listed(env, S, 2, { name: 'foreign.png', environment: OTHER_ENVIRONMENT })
    ])
    expect(pictures()).toHaveLength(1)
    expect(screen.getAllByTestId('session-image-chip').map((chip) => chip.textContent)).toEqual([
      'foreign.png, not from this session'
    ])
  })

  it('says in each chip why the file is a chip', async () => {
    const w = await world()
    await opened(w, (env) => [
      listed(env, S, 1, { name: 'other.png', environment: OTHER_ENVIRONMENT }),
      listed(env, S, 2, { name: 'report.pdf', presented: false }),
      listed(env, S, 3, { name: 'blank.png', preview: null }),
      listed(env, S, 4, { name: 'notpng.png', preview: { bytes: Uint8Array.from({ length: 64 }, () => 7) } }),
      listed(env, S, 5, { name: 'big.png', preview: { bytes: png(8, 8, { size: 48 * 1024 + 1 }) } }),
      listed(env, S, 6, { name: 'size.png', preview: { bytes: png(8, 8), width: '16', height: '16' } }),
      listed(env, S, 7, { name: 'cut.png', preview: { bytes: cut(png(8, 8), 40) } })
    ])
    expect(pictures()).toHaveLength(0)
    expect(screen.getAllByTestId('session-image-chip').map((chip) => chip.textContent)).toEqual([
      'other.png, not from this session',
      'report.pdf, not an image',
      'blank.png, no preview',
      'notpng.png, not a PNG',
      'big.png, too large',
      'size.png, size differs from its claim',
      'cut.png, could not be shown'
    ])
  })

  it('shows a file whose body is cut as a chip beside the picture that is whole', async () => {
    const w = await world()
    await opened(w, (env) => [
      listed(env, S, 1, { name: 'whole.png' }),
      listed(env, S, 2, { name: 'cut.png', preview: { bytes: cut(png(8, 8), 40) } })
    ])
    expect(pictures()).toHaveLength(1)
    expect(pictures()[0]).toHaveAccessibleName('whole.png')
    expect(screen.getAllByTestId('session-image-chip')[0]).toHaveTextContent('cut.png, could not be shown')
  })

  it('turns a picture the platform cannot decode into its name and reason, and keeps it a name when it is read again', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1, { name: 'first.png' }), listed(env, S, 2, { name: 'second.png' })])
    expect(pictures()).toHaveLength(2)
    fireEvent.error(pictures()[0])
    await waitFor(() => {
      expect(pictures()).toHaveLength(1)
    })
    expect(screen.getAllByTestId('session-image-chip').map((chip) => chip.textContent)).toEqual([
      'first.png, could not be shown'
    ])
    expect(pictures()[0]).toHaveAccessibleName('second.png')
    expect(held()).toBe('2')
    // The host lists the same file with the same thumbnail: it is the same picture, so the person
    // is not given a second try at it.
    const gate = w.controls.hold('sessionImages')
    await userEvent.click(screen.getByTestId('session-images-again'))
    await waitFor(() => {
      expect(gate.count).toBe(1)
    })
    await act(async () => {
      gate.answer(0)
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.getByTestId('session-images')).toHaveAttribute('data-status', 'listed')
    expect(pictures()).toHaveLength(1)
    expect(pictures()[0]).toHaveAccessibleName('second.png')
    expect(screen.getAllByTestId('session-image-chip').map((chip) => chip.textContent)).toEqual([
      'first.png, could not be shown'
    ])
    expect(held()).toBe('2')
  })

  it('shows a picture the platform fails to decode after the list was asked for again as a name, once the new page is given', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1, { name: 'first.png' }), listed(env, S, 2, { name: 'second.png' })])
    expect(pictures()).toHaveLength(2)
    const gate = w.controls.hold('sessionImages')
    const failing = pictures()[0]
    // Both come before the screen is drawn again: the list is asked for from its first page, and the
    // platform then reports the picture drawn before it was asked.
    act(() => {
      fireEvent.click(screen.getByTestId('session-images-again'))
      fireEvent.error(failing)
    })
    await waitFor(() => {
      expect(gate.count).toBe(1)
    })
    await act(async () => {
      gate.answer(0)
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.getByTestId('session-images')).toHaveAttribute('data-status', 'listed')
    expect(pictures()).toHaveLength(1)
    expect(pictures()[0]).toHaveAccessibleName('second.png')
    expect(screen.getAllByTestId('session-image-chip').map((chip) => chip.textContent)).toEqual([
      'first.png, could not be shown'
    ])
    expect(held()).toBe('2')
  })

  it('draws a file again when a later page gives its key another thumbnail', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1, { name: 'first.png' }), listed(env, S, 2, { name: 'second.png' })])
    const before = pictures()[0]?.getAttribute('src')
    fireEvent.error(pictures()[0])
    await waitFor(() => {
      expect(pictures()).toHaveLength(1)
    })
    w.controls.images.set(S, [
      listed(w.environment, S, 1, { name: 'first.png', preview: { bytes: png(8, 8, { size: 256 }) } }),
      listed(w.environment, S, 2, { name: 'second.png' })
    ])
    await userEvent.click(screen.getByTestId('session-images-again'))
    await waitFor(() => {
      expect(pictures()).toHaveLength(2)
    })
    expect(screen.queryAllByTestId('session-image-chip')).toHaveLength(0)
    expect(pictures()[0]).toHaveAccessibleName('first.png')
    expect(pictures()[0]?.getAttribute('src')).not.toBe(before)
  })

  it('changes nothing when the platform fails to decode a thumbnail that the list no longer holds for its key', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1, { name: 'first.png' }), listed(env, S, 2, { name: 'second.png' })])
    const before = pictures()[0]?.getAttribute('src')
    const gate = w.controls.hold('sessionImages')
    w.controls.images.set(S, [
      listed(w.environment, S, 1, { name: 'first.png', preview: { bytes: png(8, 8, { size: 256 }) } }),
      listed(w.environment, S, 2, { name: 'second.png' })
    ])
    const failing = pictures()[0]
    await userEvent.click(screen.getByTestId('session-images-again'))
    await waitFor(() => {
      expect(gate.count).toBe(1)
    })
    await act(async () => {
      // The page is applied, and the screen has not been drawn from it when the platform reports the
      // thumbnail it was given before: that is the old render's report of the old thumbnail.
      gate.answer(0)
      await new Promise((resolve) => setTimeout(resolve, 0))
      fireEvent.error(failing)
    })
    expect(screen.getByTestId('session-images')).toHaveAttribute('data-status', 'listed')
    expect(pictures()).toHaveLength(2)
    expect(pictures()[0]?.getAttribute('src')).not.toBe(before)
    expect(screen.queryAllByTestId('session-image-chip')).toHaveLength(0)
  })

  it('draws a file again after the connection ended and returned', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1, { name: 'first.png' }), listed(env, S, 2, { name: 'second.png' })])
    fireEvent.error(pictures()[0])
    await waitFor(() => {
      expect(pictures()).toHaveLength(1)
    })
    act(() => {
      w.controls.setConnected(false)
      w.controls.setConnected(true)
    })
    await waitFor(() => {
      expect(pictures()).toHaveLength(2)
    })
    expect(screen.queryAllByTestId('session-image-chip')).toHaveLength(0)
  })

  it('draws a file again after the opening was replaced', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1, { name: 'first.png' }), listed(env, S, 2, { name: 'second.png' })])
    fireEvent.error(pictures()[0])
    await waitFor(() => {
      expect(pictures()).toHaveLength(1)
    })
    await userEvent.click(screen.getByText('replace opening'))
    await waitFor(() => {
      expect(pictures()).toHaveLength(2)
    })
    expect(screen.queryAllByTestId('session-image-chip')).toHaveLength(0)
  })

  it('names each drawn picture by its file, and the caption beside it is not read a second time', async () => {
    const w = await world()
    await opened(w, (env) => [
      listed(env, S, 1, { name: 'first.png' }),
      listed(env, S, 2, { name: 'foreign.png', environment: OTHER_ENVIRONMENT })
    ])
    expect(pictures()).toHaveLength(1)
    expect(pictures()[0]).toHaveAccessibleName('first.png')
    expect(screen.getByText('first.png')).toHaveAttribute('aria-hidden', 'true')
    expect(screen.getAllByTestId('session-image-chip')[0]).toHaveTextContent('foreign.png')
  })

  it('says the host must be updated and draws nothing when the host does not list the pictures', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1)])
    expect(pictures()).toHaveLength(1)
    w.controls.images.notServed(true)
    await userEvent.click(screen.getByTestId('session-images-again'))
    await waitFor(() => {
      expect(screen.getByTestId('session-images-note').textContent).toContain('Update the host')
    })
    expect(pictures()).toHaveLength(0)
    expect(held()).toBe('0')
  })

  it("clears the pictures and says the host's words for any other refusal as not permitted", async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1)])
    w.controls.images.refuse('PERMISSION_DENIED', 'This share no longer reaches the session.')
    await userEvent.click(screen.getByTestId('session-images-again'))
    await waitFor(() => {
      expect(screen.getByTestId('session-images-note').textContent).toBe('This share no longer reaches the session.')
    })
    expect(pictures()).toHaveLength(0)
    expect(held()).toBe('0')
  })

  it('clears the pictures when the host refuses the list because privacy mode is on', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1)])
    w.controls.images.refuse('RESOURCE_UNAVAILABLE', 'Privacy mode is on.')
    await userEvent.click(screen.getByTestId('session-images-again'))
    await waitFor(() => {
      expect(held()).toBe('0')
    })
    expect(pictures()).toHaveLength(0)
  })

  it('clears the pictures when the connection ends', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1)])
    expect(held()).toBe('1')
    act(() => {
      w.controls.setConnected(false)
    })
    await waitFor(() => {
      expect(held()).toBe('0')
    })
    // With no connection nothing asks the host: the list waits, and has no refusal to show.
    expect(screen.getByTestId('session-images')).toHaveAttribute('data-status', 'idle')
  })

  it('clears the pictures when the session ends', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1)])
    expect(held()).toBe('1')
    await userEvent.click(screen.getByText('end session'))
    await waitFor(() => {
      expect(held()).toBe('0')
    })
  })

  it('replaces the pictures with the host’s new list when it is read again', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1), listed(env, S, 2)])
    expect(held()).toBe('2')
    w.controls.images.set(S, [listed(w.environment, S, 2)])
    await userEvent.click(screen.getByTestId('session-images-again'))
    await waitFor(() => {
      expect(held()).toBe('1')
    })
    expect(screen.getByText('shot-2.png')).toBeInTheDocument()
    expect(screen.queryByText('shot-1.png')).toBeNull()
  })

  it('asks for no page after the 64th entry', async () => {
    const w = await world()
    w.controls.images.pageSize(30)
    await opened(w, (env) => Array.from({ length: 100 }, (_, i) => listed(env, S, i + 1)))
    await waitFor(() => {
      expect(held()).toBe('64')
    })
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20))
    })
    expect(w.controls.images.asked).toHaveLength(3)
    expect(screen.getByTestId('session-images-capped')).toBeInTheDocument()
  })

  it('drops the answer of a read made under an opening that was replaced', async () => {
    const w = await world()
    const gate = w.controls.hold('sessionImages')
    w.controls.images.set(S, [listed(w.environment, S, 1, { name: 'old-list.png' })])
    render(
      <AppProvider port={w.port}>
        <Pictures sessionId={S} />
      </AppProvider>
    )
    await userEvent.click(await screen.findByTestId('session-images-toggle'))
    await waitFor(() => {
      expect(gate.count).toBe(1)
    })
    w.controls.images.set(S, [listed(w.environment, S, 2, { name: 'new-list.png' })])
    await userEvent.click(screen.getByText('replace opening'))
    await waitFor(() => {
      expect(gate.count).toBe(2)
    })
    gate.answer(1)
    await screen.findByText('new-list.png')
    await act(async () => {
      gate.answer(0)
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.queryByText('old-list.png')).toBeNull()
    expect(held()).toBe('1')
  })

  it('holds nothing of the old connection when it ends and a new one begins in one batch, while the replacement page is held', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1, { name: 'old-list.png' })])
    expect(held()).toBe('1')
    const gate = w.controls.hold('sessionImages')
    w.controls.images.set(S, [listed(w.environment, S, 2, { name: 'new-list.png' })])
    // The page's feed can deliver an end and the next connection together: one render sees only the
    // new connection, and the held set must not outlive the old one.
    act(() => {
      w.controls.setConnected(false)
      w.controls.setConnected(true)
      w.controls.replaceConnection()
    })
    await waitFor(() => {
      expect(gate.count).toBe(1)
    })
    expect(held()).toBe('0')
    expect(screen.queryByText('old-list.png')).toBeNull()
    expect(pictures()).toHaveLength(0)
    await act(async () => {
      gate.answer(0)
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.getByText('new-list.png')).toBeInTheDocument()
    expect(held()).toBe('1')
  })

  it('reads the list again after a connection ended and returned in one batch under the same link', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1, { name: 'old-list.png' })])
    const gate = w.controls.hold('sessionImages')
    w.controls.images.set(S, [listed(w.environment, S, 2, { name: 'new-list.png' })])
    act(() => {
      w.controls.setConnected(false)
      w.controls.setConnected(true)
    })
    await waitFor(() => {
      expect(gate.count).toBe(1)
    })
    expect(held()).toBe('0')
    expect(screen.queryByText('old-list.png')).toBeNull()
    await act(async () => {
      gate.answer(0)
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.getByText('new-list.png')).toBeInTheDocument()
  })

  it('asks for no further page when the connection ends while a page is on its way', async () => {
    const w = await world()
    w.controls.images.set(S, [
      listed(w.environment, S, 1),
      listed(w.environment, S, 2),
      listed(w.environment, S, 3)
    ])
    const gate = w.controls.hold('sessionImages')
    render(
      <AppProvider port={w.port}>
        <Pictures sessionId={S} />
      </AppProvider>
    )
    await userEvent.click(await screen.findByTestId('session-images-toggle'))
    await waitFor(() => {
      expect(gate.count).toBe(1)
    })
    // The feed delivers the end and the page's reply comes before the screen has drawn the end: the
    // page it names is not asked for, since what it was a page of is gone.
    await act(async () => {
      w.controls.setConnected(false)
      gate.answer(0)
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(gate.count).toBe(1)
    expect(held()).toBe('0')
  })

  it('keeps the list and asks the host nothing when a state is delivered that changes nothing of the connection', async () => {
    const w = await world()
    await opened(w, (env) => [listed(env, S, 1), listed(env, S, 2)])
    expect(held()).toBe('2')
    const asked = w.controls.images.asked.length
    // A second follower of the feed tells when the state reached the page: followers are given each
    // state in the order they began following, so the list's own follower has had it by then.
    let stop: () => void = () => undefined
    const arrived = new Promise<void>((resolve) => {
      stop = w.port.watchConnection(
        (state) => {
          if (state.inbox_epoch === 2) resolve()
        },
        () => undefined
      )
    })
    act(() => {
      w.controls.setInboxEpoch(2)
    })
    await act(async () => {
      await arrived
    })
    stop()
    expect(held()).toBe('2')
    expect(pictures()).toHaveLength(2)
    expect(w.controls.images.asked).toHaveLength(asked)
  })

  it('holds nothing of the old opening when the opening changes in one render, while the replacement page is held', async () => {
    const w = await world()
    await w.port.openSession({ sessionId: S, grantId: null, opening: 'opening-a' })
    w.controls.images.set(S, [listed(w.environment, S, 1, { name: 'old-list.png' })])
    const tree = (token: string) => (
      <AppProvider port={w.port}>
        <Reading token={token} />
      </AppProvider>
    )
    const view = render(tree('opening-a'))
    await userEvent.click(await screen.findByTestId('session-images-toggle'))
    await screen.findByTestId('session-images-list')
    expect(held()).toBe('1')
    // The next opening is made under a token of its own, and the screen is given it at once.
    await w.port.openSession({ sessionId: S, grantId: null, opening: 'opening-b' })
    const gate = w.controls.hold('sessionImages')
    w.controls.images.set(S, [listed(w.environment, S, 2, { name: 'new-list.png' })])
    view.rerender(tree('opening-b'))
    await waitFor(() => {
      expect(gate.count).toBe(1)
    })
    expect(held()).toBe('0')
    expect(screen.queryByText('old-list.png')).toBeNull()
    await act(async () => {
      gate.answer(0)
      await new Promise((resolve) => setTimeout(resolve, 0))
    })
    expect(screen.getByText('new-list.png')).toBeInTheDocument()
  })
})
