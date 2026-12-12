/**
 * The remote images that the person asked for in a conversation, held in the stream's memory for one
 * opening of the session and nowhere else.
 *
 * An image is imported by the host only when the person presses the control of that image. The bytes
 * become an object URL that stands in a map by address. Every object URL is revoked when the stream
 * goes or the opening changes, and what an import that ends after that would have made is never made.
 * A refused import is kept as its own words, under the address, until the person asks again.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from 'react'

import { failureMessage, type HostPort } from '../../host/port'

/** What an opening has imported or been refused. */
interface Held {
  readonly opening: string
  readonly urls: ReadonlyMap<string, string>
  readonly failures: ReadonlyMap<string, string>
}

/** The state of one opening, alive until it is replaced or the stream goes. */
interface Scope {
  readonly opening: string
  live: boolean
  /** The object URLs made under this opening, which are revoked when it ends. */
  readonly made: Map<string, string>
  /** The addresses whose import has not ended. */
  readonly asking: Set<string>
}

const NONE: ReadonlyMap<string, string> = new Map()

/** What the stream draws and how it asks. */
export interface Images {
  /** The object URL of each imported image, by address. */
  readonly urls: ReadonlyMap<string, string>
  /** The words of each refused import, by address. */
  readonly failures: ReadonlyMap<string, string>
  readonly importImage: (url: string) => void
}

/** The held state as it is for `opening`: nothing, where it was held for another. */
function within(held: Held, opening: string): Held {
  return held.opening === opening ? held : { opening, urls: NONE, failures: NONE }
}

function without(map: ReadonlyMap<string, string>, key: string): ReadonlyMap<string, string> {
  if (!map.has(key)) return map
  const next = new Map(map)
  next.delete(key)
  return next
}

export function useImages(port: Pick<HostPort, 'importRemoteImage'>, opening: string): Images {
  const [held, setHeld] = useState<Held>({ opening, urls: NONE, failures: NONE })
  const scope = useRef<Scope | null>(null)

  useEffect(() => {
    const mine: Scope = { opening, live: true, made: new Map(), asking: new Set() }
    scope.current = mine
    return () => {
      mine.live = false
      for (const made of mine.made.values()) URL.revokeObjectURL(made)
      mine.made.clear()
    }
  }, [opening])

  const importImage = useCallback(
    (url: string) => {
      const mine = scope.current
      if (mine === null || !mine.live || mine.asking.has(url) || mine.made.has(url)) return
      mine.asking.add(url)
      // Asking again takes away the words of the last refusal.
      setHeld((current) => {
        const now = within(current, mine.opening)
        return { ...now, failures: without(now.failures, url) }
      })
      port.importRemoteImage(url).then(
        (imported) => {
          mine.asking.delete(url)
          if (!mine.live) return
          const made = URL.createObjectURL(new Blob([new Uint8Array(imported.bytes)], { type: imported.media_type }))
          mine.made.set(url, made)
          setHeld((current) => {
            const now = within(current, mine.opening)
            return { ...now, urls: new Map(now.urls).set(url, made) }
          })
        },
        (failure: unknown) => {
          mine.asking.delete(url)
          if (!mine.live) return
          setHeld((current) => {
            const now = within(current, mine.opening)
            return { ...now, failures: new Map(now.failures).set(url, failureMessage(failure)) }
          })
        }
      )
    },
    [port]
  )

  const { urls, failures } = within(held, opening)
  // One object for as long as nothing in it changed, so that the rows that hold it are not drawn again for a render that
  // changed none of it.
  return useMemo(() => ({ urls, failures, importImage }), [urls, failures, importImage])
}
