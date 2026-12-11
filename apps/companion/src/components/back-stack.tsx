/**
 * The phone's Back: one stack of the surfaces that are open, and the one place that decides what a
 * Back does.
 *
 * The platform's Back reaches the page as an event of the host port, not as a move through the
 * browser's history, so no surface holds a history entry. Each surface that a Back should close
 * registers an item while it is open; a Back closes the item on top and nothing else; a Back with no
 * item left asks the host to leave the application.
 *
 * The order is by layer, never by the order of registration: the place, the pages inside it, the
 * place's sheets, the shell's settings sheet, the pages inside the settings. A sheet can open late,
 * after the settings, and the person sees the settings on top of it.
 *
 * The stack belongs to the provider that the phone's root mounts. The desktop has no provider, so a
 * desktop surface registers nothing.
 */
import { createContext, useContext, useLayoutEffect, useMemo, useRef, type ReactNode } from 'react'
import { flushSync } from 'react-dom'

/** The layers, lowest first. */
export const BACK_LAYER = {
  place: 1,
  page: 2,
  sheet: 3,
  settings: 4,
  settingsPage: 5
} as const

/** What the stack asks of the host: the platform's Back, and leaving the application. */
export interface BackSource {
  /** Tells `listener` each Back. Returns the function that stops it. */
  onPlatformBack(listener: () => void): () => void
  /** Moves the application to the background; it keeps running. */
  leaveApp(): Promise<void>
}

interface Item {
  readonly layer: number
  readonly order: number
  /** Whether a Back has already asked this item to close and the screen has not changed since. */
  asked: boolean
  readonly back: () => void
}

interface Registry {
  register(layer: number, back: () => void): () => void
}

const Stack = createContext<Registry | null>(null)

export function BackStackProvider({
  source,
  children
}: {
  readonly source: BackSource
  readonly children: ReactNode
}): ReactNode {
  const items = useRef<Item[]>([])
  const counter = useRef(0)
  const registry = useMemo<Registry>(() => {
    // A change of the stack is a new screen: a Back that comes after it is a new Back.
    const settle = (): void => {
      for (const item of items.current) item.asked = false
    }
    return {
      register(layer, back) {
        const item: Item = { layer, order: counter.current, asked: false, back }
        counter.current += 1
        items.current = [...items.current, item]
        settle()
        return () => {
          items.current = items.current.filter((other) => other !== item)
          settle()
        }
      }
    }
  }, [])

  // A layout effect, so that the stack hears a Back from the commit on which it first stands.
  useLayoutEffect(
    () =>
      source.onPlatformBack(() => {
        // The item on top that no Back has asked yet: a second Back before the screen changes goes to
        // the next one.
        let top: Item | null = null
        for (const item of items.current) {
          if (item.asked) continue
          if (top === null || item.layer > top.layer || (item.layer === top.layer && item.order > top.order)) {
            top = item
          }
        }
        if (top === null) {
          source.leaveApp().catch(() => undefined)
          return
        }
        top.asked = true
        // The change that the item makes is committed before this returns, so a Back that comes at
        // once reads the stack as the first one left it: the item gone, or standing again under the
        // name of its new screen. An item that changes nothing stays marked and is passed.
        flushSync(top.back)
      }),
    [source]
  )

  return <Stack.Provider value={registry}>{children}</Stack.Provider>
}

/**
 * Stands in the stack for as long as `active` is true. `back` is what a Back that reaches this item
 * does: it closes the surface, and it does not refuse. It is read when the Back comes, so it needs no
 * stable identity.
 *
 * A surface that stays open while its own screen changes (the shell moving from the account page to
 * the session it was opened over, a page that walks through steps) names the screen it shows. A new
 * name is a new screen: the item stands again, and a Back that came before the change is spent. A
 * surface that closes with its Back needs no name, since its item leaves the stack with it.
 */
export function useBackItem(layer: number, active: boolean, back: () => void, screen?: string): void {
  const registry = useContext(Stack)
  const latest = useRef(back)
  useLayoutEffect(() => {
    latest.current = back
  })
  useLayoutEffect(() => {
    if (registry === null || !active) return undefined
    return registry.register(layer, () => {
      latest.current()
    })
  }, [registry, layer, active, screen])
}
