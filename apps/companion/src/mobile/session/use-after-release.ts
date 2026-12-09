/**
 * A value that changes only while no pointer is down. A press that begins on a control ends on that
 * control where it began, so a change of layout that the press itself asks for (a focus change that swaps
 * the rows of a foot) waits for the pointer's release and then shows the latest value.
 */

import { useEffect, useLayoutEffect, useRef, useState } from 'react'

export function useAfterRelease<T>(value: T): T {
  const [shown, setShown] = useState(value)
  const down = useRef(false)
  const latest = useRef(value)
  useLayoutEffect(() => {
    latest.current = value
  }, [value])

  useEffect(() => {
    const press = () => {
      down.current = true
    }
    const release = () => {
      down.current = false
      setShown(latest.current)
    }
    window.addEventListener('pointerdown', press, true)
    window.addEventListener('pointerup', release, true)
    window.addEventListener('pointercancel', release, true)
    return () => {
      window.removeEventListener('pointerdown', press, true)
      window.removeEventListener('pointerup', release, true)
      window.removeEventListener('pointercancel', release, true)
    }
  }, [])

  useEffect(() => {
    if (!down.current) setShown(value)
  }, [value])

  return shown
}
